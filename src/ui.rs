use std::ffi::c_void;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop};
use tao::platform::windows::WindowExtWindows;
use tao::window::WindowBuilder;
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HWND};
use windows_sys::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowW, LoadImageW, SendMessageW, SetForegroundWindow, ShowWindow, HICON, ICON_BIG,
    ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR, SW_RESTORE, WM_SETICON,
};
use wry::{WebContext, WebViewBuilder};

use crate::config::{json_escape, status_path, AppConfig, TempUnit};
use crate::hid_display::{DisplayFrame, HidPanel};
use crate::installer::{
    browse_folder_dialog, launch_elevated, launch_install_elevated, probe_service_state,
};
use crate::sensors::{detect_cpu_identity, NvidiaGpuReader, SystemMetrics};
use crate::tray;
use crate::widget;

static UI_HTML: &str = include_str!("ui.html");
static LOGO_PNG: &[u8] = include_bytes!("../assets/logo.png");
static APP_ICO: &[u8] = include_bytes!("../assets/app.ico");

const UI_MUTEX: &str = r"Local\NAPH_AIOshow_UI";
const WINDOW_TITLE: &str = "NAPH-AIOshow";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn run_ui_window() -> Result<()> {
    // Single-instance check: if NAPH-AIOshow window is already open, bring it to front!
    let mutex_name = wide_null(UI_MUTEX);
    let mutex = unsafe { CreateMutexW(ptr::null(), 0, mutex_name.as_ptr()) };
    if unsafe { GetLastError() } == 183 {
        if !mutex.is_null() {
            unsafe { CloseHandle(mutex) };
        }
        let wtitle = wide_null(WINDOW_TITLE);
        let existing = unsafe { FindWindowW(ptr::null(), wtitle.as_ptr()) };
        if !existing.is_null() {
            unsafe {
                ShowWindow(existing, SW_RESTORE);
                SetForegroundWindow(existing);
            }
        }
        return Ok(());
    }

    // Start private loopback API thread (strictly 127.0.0.1 ephemeral port, dies when window closes)
    let listener = TcpListener::bind("127.0.0.1:0").context("Failed to bind local API socket")?;
    let port = listener.local_addr()?.port();
    let url = format!("http://127.0.0.1:{}/", port);
    listener.set_nonblocking(true)?;

    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = Arc::clone(&stop);

    let srv_thread = std::thread::spawn(move || {
        while !stop_srv.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _)) => {
                    std::thread::spawn(move || {
                        let _ = handle_client(stream);
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(_) => {
                    std::thread::sleep(Duration::from_millis(80));
                }
            }
        }
    });

    // Writable WebView2 user-data directory under %LOCALAPPDATA% (so Program Files install never fails!)
    let webview_data_dir = std::env::var("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir())
        .join("NAPH-AIOshow")
        .join("WebView2");
    let _ = fs::create_dir_all(&webview_data_dir);

    let event_loop = EventLoop::new();
    let window = WindowBuilder::new()
        .with_title(WINDOW_TITLE)
        .with_inner_size(LogicalSize::new(950.0, 695.0))
        .with_min_inner_size(LogicalSize::new(780.0, 580.0))
        .with_visible(false)
        .build(&event_loop)
        .context("Failed to create NAPH-AIOshow application window")?;

    // Apply Windows 11 dark titlebar + matching caption color (#0b0e14) + embedded ARGB icon
    let hwnd = window.hwnd() as HWND;
    apply_native_window_chrome(hwnd);

    let mut web_context = WebContext::new(Some(webview_data_dir));
    let webview_res = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_url(&url)
        .with_background_color((11, 14, 20, 255))
        .with_devtools(cfg!(debug_assertions))
        .build(&window);

    let _webview = match webview_res {
        Ok(wv) => {
            window.set_visible(true);
            wv
        }
        Err(_) => {
            // Graceful fallback only if WebView2 Runtime was stripped from Windows
            let _ = Command::new("cmd.exe")
                .args(["/C", "start", "", &url])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn();
            std::thread::sleep(Duration::from_secs(60));
            stop.store(true, Ordering::SeqCst);
            let _ = srv_thread.join();
            if !mutex.is_null() {
                unsafe { CloseHandle(mutex) };
            }
            return Ok(());
        }
    };

    let stop_loop = Arc::clone(&stop);
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                stop_loop.store(true, Ordering::SeqCst);
                *control_flow = ControlFlow::Exit;
            }
            Event::LoopDestroyed => {
                stop_loop.store(true, Ordering::SeqCst);
                if !mutex.is_null() {
                    unsafe { CloseHandle(mutex) };
                }
            }
            _ => {}
        }
    });
}

fn apply_native_window_chrome(hwnd: HWND) {
    unsafe {
        // Dark mode titlebar (Windows 10 20H1+ & Windows 11)
        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            (&dark as *const i32).cast::<c_void>(),
            std::mem::size_of::<i32>() as u32,
        );

        // Seamless caption background color matching #0b0e14 (COLORREF is 0x00BBGGRR)
        let caption_rgb: u32 = 0x0014_0E0B;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CAPTION_COLOR as u32,
            (&caption_rgb as *const u32).cast::<c_void>(),
            std::mem::size_of::<u32>() as u32,
        );

        // Set custom embedded app icon (Resource ID = 1) for both titlebar & taskbar
        let hinst = GetModuleHandleW(ptr::null());
        let icon_big = LoadImageW(
            hinst,
            1usize as *const u16,
            IMAGE_ICON,
            48,
            48,
            LR_DEFAULTCOLOR,
        ) as HICON;
        if !icon_big.is_null() {
            SendMessageW(hwnd, WM_SETICON, ICON_BIG as usize, icon_big as isize);
        }
        let icon_small = LoadImageW(
            hinst,
            1usize as *const u16,
            IMAGE_ICON,
            16,
            16,
            LR_DEFAULTCOLOR,
        ) as HICON;
        if !icon_small.is_null() {
            SendMessageW(hwnd, WM_SETICON, ICON_SMALL as usize, icon_small as isize);
        }
    }
}

fn read_http_request(stream: &mut TcpStream) -> Result<(String, String, String)> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let mut raw = Vec::with_capacity(2048);
    let mut chunk = [0u8; 2048];
    let mut header_end: Option<usize> = None;
    let mut content_length: usize = 0;

    loop {
        let n = match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                break;
            }
            Err(e) => return Err(e.into()),
        };
        raw.extend_from_slice(&chunk[..n]);

        if header_end.is_none() {
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = Some(pos + 4);
                let hdr_str = String::from_utf8_lossy(&raw[..pos]);
                for line in hdr_str.lines() {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            content_length = v.trim().parse::<usize>().unwrap_or(0);
                        }
                    }
                }
            }
        }

        if let Some(hend) = header_end {
            if raw.len() >= hend + content_length {
                break;
            }
        }
        if raw.len() > 64 * 1024 {
            break;
        }
    }

    if raw.is_empty() {
        return Ok((String::new(), String::new(), String::new()));
    }

    let hend = header_end.unwrap_or(raw.len());
    let hdr_str = String::from_utf8_lossy(&raw[..hend]);
    let first_line = hdr_str.lines().next().unwrap_or("");
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("GET").to_string();
    let path = parts.next().unwrap_or("/").to_string();

    let body_end = (hend + content_length).min(raw.len());
    let body = if hend < raw.len() {
        String::from_utf8_lossy(&raw[hend..body_end])
            .trim()
            .to_string()
    } else {
        String::new()
    };

    Ok((method, path, body))
}

fn handle_client(mut stream: TcpStream) -> Result<()> {
    let (method, path, body) = read_http_request(&mut stream)?;
    if method.is_empty() {
        return Ok(());
    }

    match (method.as_str(), path.as_str()) {
        ("GET", "/") | ("GET", "/index.html") => {
            respond(&mut stream, "200 OK", "text/html; charset=utf-8", UI_HTML)?;
        }
        ("GET", "/logo.png") => {
            respond_bytes(&mut stream, "200 OK", "image/png", LOGO_PNG)?;
        }
        ("GET", "/favicon.ico") => {
            respond_bytes(&mut stream, "200 OK", "image/x-icon", APP_ICO)?;
        }
        ("GET", "/api/status") => {
            let json = build_combined_status_json();
            respond(&mut stream, "200 OK", "application/json; charset=utf-8", &json)?;
        }
        ("POST", "/api/tray/open") => match tray::launch_tray() {
            Ok(()) => respond(&mut stream, "200 OK", "text/plain; charset=utf-8", "OK")?,
            Err(e) => respond(
                &mut stream,
                "500 Internal Server Error",
                "text/plain; charset=utf-8",
                &format!("{:#}", e),
            )?,
        },
        ("POST", "/api/tray/close") => {
            tray::close_tray();
            respond(&mut stream, "200 OK", "text/plain; charset=utf-8", "OK")?;
        }
        ("POST", "/api/browse-folder") => {
            let init = parse_form_param(&body, "dir").unwrap_or_default();
            match browse_folder_dialog(&init) {
                Ok(Some(path)) => respond(&mut stream, "200 OK", "text/plain; charset=utf-8", &path)?,
                Ok(None) => respond(&mut stream, "200 OK", "text/plain; charset=utf-8", "")?,
                Err(e) => respond(
                    &mut stream,
                    "500 Internal Server Error",
                    "text/plain; charset=utf-8",
                    &format!("{:#}", e),
                )?,
            }
        }
        ("POST", "/api/install") => {
            let custom_dir = parse_form_param(&body, "dir");
            match launch_install_elevated(custom_dir.as_deref()) {
                Ok(()) => respond(&mut stream, "200 OK", "text/plain; charset=utf-8", "STARTED")?,
                Err(e) => respond(
                    &mut stream,
                    "500 Internal Server Error",
                    "text/plain; charset=utf-8",
                    &format!("{:#}", e),
                )?,
            }
        }
        ("POST", "/api/uninstall") => match launch_elevated("--uninstall-elevated", false) {
            Ok(()) => respond(&mut stream, "200 OK", "text/plain; charset=utf-8", "STARTED")?,
            Err(e) => respond(
                &mut stream,
                "500 Internal Server Error",
                "text/plain; charset=utf-8",
                &format!("{:#}", e),
            )?,
        },
        ("POST", "/api/widget/open") => match widget::launch_widget() {
            Ok(()) => respond(&mut stream, "200 OK", "text/plain; charset=utf-8", "OK")?,
            Err(e) => respond(
                &mut stream,
                "500 Internal Server Error",
                "text/plain; charset=utf-8",
                &format!("{:#}", e),
            )?,
        },
        ("POST", "/api/widget/close") => {
            widget::close_widget();
            respond(&mut stream, "200 OK", "text/plain; charset=utf-8", "OK")?;
        }
        ("POST", "/api/widget/autostart") => {
            let enabled = body.contains("enabled=1") || body.contains("enabled=true");
            match widget::set_widget_autostart(enabled) {
                Ok(()) => respond(&mut stream, "200 OK", "text/plain; charset=utf-8", "OK")?,
                Err(e) => respond(
                    &mut stream,
                    "500 Internal Server Error",
                    "text/plain; charset=utf-8",
                    &format!("{:#}", e),
                )?,
            }
        }
        ("POST", "/api/config") => {
            let mut cfg = AppConfig::load();
            for pair in body.split('&') {
                if let Some((k, v)) = pair.split_once('=') {
                    match k {
                        "unit" => {
                            cfg.unit = if v.eq_ignore_ascii_case("F") {
                                TempUnit::Fahrenheit
                            } else {
                                TempUnit::Celsius
                            };
                        }
                        "display_mode" => {
                            if let Ok(m) = v.parse::<u8>() {
                                cfg.display_mode = m.min(1);
                            }
                        }
                        "interval_ms" => {
                            if let Ok(ms) = v.parse::<u64>() {
                                cfg.interval_ms = ms.clamp(100, 1000);
                            }
                        }
                        "widget_topmost" => {
                            cfg.widget_topmost = v == "1" || v.eq_ignore_ascii_case("true");
                        }
                        "widget_compact" => {
                            cfg.widget_compact = v == "1" || v.eq_ignore_ascii_case("true");
                        }
                        "widget_opacity" => {
                            if let Ok(op) = v.parse::<u8>() {
                                cfg.widget_opacity = op.clamp(140, 255);
                            }
                        }
                        _ => {}
                    }
                }
            }
            match cfg.save() {
                Ok(()) => respond(&mut stream, "200 OK", "text/plain; charset=utf-8", "OK")?,
                Err(e) => respond(
                    &mut stream,
                    "500 Internal Server Error",
                    "text/plain; charset=utf-8",
                    &format!("Không lưu được config.ini: {}", e),
                )?,
            }
        }
        ("POST", p) if p.starts_with("/api/test") => {
            let temp = p
                .split("temp=")
                .nth(1)
                .and_then(|s| s.parse::<f32>().ok())
                .unwrap_or(68.0);
            match HidPanel::open_any().and_then(|panel| {
                panel.send_frame(&DisplayFrame {
                    cpu_temp_c: temp,
                    ..Default::default()
                })
            }) {
                Ok(()) => respond(&mut stream, "200 OK", "text/plain; charset=utf-8", "OK")?,
                Err(e) => respond(
                    &mut stream,
                    "500 Internal Server Error",
                    "text/plain; charset=utf-8",
                    &format!("{:#}", e),
                )?,
            }
        }
        _ => {
            respond(
                &mut stream,
                "404 Not Found",
                "text/plain; charset=utf-8",
                "Not found",
            )?;
        }
    }

    Ok(())
}

fn build_combined_status_json() -> String {
    let svc = probe_service_state();
    let cfg = AppConfig::load();
    let w_running = widget::is_widget_running();
    let w_autostart = widget::is_widget_autostart();
    let t_running = tray::is_tray_running();

    let svc_fields = format!(
        concat!(
            "  \"ui_version\": \"{}\",\n",
            "  \"install_dir\": \"{}\",\n",
            "  \"service_installed\": {},\n",
            "  \"service_running\": {},\n",
            "  \"pawnio_installed\": {},\n",
            "  \"install_message\": \"{}\",\n",
            "  \"tray_running\": {},\n",
            "  \"widget_running\": {},\n",
            "  \"widget_autostart\": {},\n",
            "  \"widget_topmost\": {},\n",
            "  \"widget_compact\": {},\n",
            "  \"widget_opacity\": {}"
        ),
        env!("CARGO_PKG_VERSION"),
        json_escape(&svc.install_dir),
        svc.service_installed,
        svc.service_running,
        svc.pawnio_installed,
        json_escape(&svc.install_message),
        t_running,
        w_running,
        w_autostart,
        cfg.widget_topmost,
        cfg.widget_compact,
        cfg.widget_opacity,
    );

    if svc.service_running {
        if let Ok(raw) = fs::read_to_string(status_path()) {
            let trimmed = raw.trim();
            if trimmed.ends_with('}') {
                let prefix = &trimmed[..trimmed.len() - 1];
                return format!("{},\n{}\n}}", prefix.trim_end(), svc_fields);
            }
        }
    }

    let cpu = detect_cpu_identity();
    let ram = SystemMetrics::read_ram_load();
    let (panel_name, panel_pid, panel_ok) = match HidPanel::open_any() {
        Ok(p) => (p.model_name.to_string(), p.pid_string(), true),
        Err(_) => ("Chưa phát hiện".to_string(), "--".to_string(), false),
    };
    let (gpu_name, gpu_temp_json, gpu_load) = match NvidiaGpuReader::try_open() {
        Some(g) => {
            let (gt, gl) = g.read();
            (
                g.name.clone(),
                gt.map(|v| format!("{:.1}", v))
                    .unwrap_or_else(|| "null".to_string()),
                gl,
            )
        }
        None => ("Not detected".to_string(), "null".to_string(), 0),
    };

    format!(
        concat!(
            "{{\n",
            "  \"version\": \"{}\",\n",
            "  \"updated_unix\": 0,\n",
            "  \"cpu_vendor\": \"{}\",\n",
            "  \"cpu_name\": \"{}\",\n",
            "  \"cpu_driver\": \"Chưa chạy Service\",\n",
            "  \"pawnio_version\": \"{}\",\n",
            "  \"panel_name\": \"{}\",\n",
            "  \"panel_pid\": \"{}\",\n",
            "  \"panel_connected\": {},\n",
            "  \"cpu_temp_c\": null,\n",
            "  \"cpu_load\": 0,\n",
            "  \"gpu_name\": \"{}\",\n",
            "  \"gpu_temp_c\": {},\n",
            "  \"gpu_load\": {},\n",
            "  \"ram_load\": {},\n",
            "  \"unit\": \"{}\",\n",
            "  \"display_mode\": {},\n",
            "  \"interval_ms\": {},\n",
            "  \"last_error\": \"\",\n",
            "{}\n",
            "}}"
        ),
        env!("CARGO_PKG_VERSION"),
        json_escape(&cpu.vendor_str),
        json_escape(&cpu.brand),
        if svc.pawnio_installed {
            "Đã cài"
        } else {
            "Sẽ tự cài khi bấm Cài đặt"
        },
        json_escape(&panel_name),
        json_escape(&panel_pid),
        panel_ok,
        json_escape(&gpu_name),
        gpu_temp_json,
        gpu_load,
        ram,
        cfg.unit.as_str(),
        cfg.display_mode,
        cfg.interval_ms,
        svc_fields
    )
}

fn parse_form_param(body: &str, key: &str) -> Option<String> {
    for pair in body.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(url_decode(v));
            }
        }
    }
    None
}

fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                    if let Ok(val) = u8::from_str_radix(hex, 16) {
                        out.push(val);
                        i += 3;
                        continue;
                    }
                }
                out.push(b'%');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

fn respond(stream: &mut TcpStream, status: &str, content_type: &str, body: &str) -> Result<()> {
    respond_bytes(stream, status, content_type, body.as_bytes())
}

fn respond_bytes(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
) -> Result<()> {
    let header = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        status,
        content_type,
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()?;
    let _ = stream.shutdown(std::net::Shutdown::Write);
    Ok(())
}
