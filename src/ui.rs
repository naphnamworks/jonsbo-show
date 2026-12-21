use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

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
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn run_ui_server(open_browser: bool) -> Result<()> {
    let listener =
        TcpListener::bind("127.0.0.1:0").context("Failed to bind local UI HTTP server")?;
    let port = listener.local_addr()?.port();
    let url = format!("http://127.0.0.1:{}/", port);

    if open_browser {
        let _ = Command::new("cmd.exe")
            .args(["/C", "start", "", &url])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }

    listener.set_nonblocking(true)?;
    let stop = Arc::new(AtomicBool::new(false));
    let mut seen_client = false;
    let mut last_activity = Instant::now();

    while !stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _)) => {
                seen_client = true;
                last_activity = Instant::now();
                let _ = handle_client(stream, &stop);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                // Auto-exit cleanly 15s after the user closes the browser tab (or 45s if browser never opened)
                let idle_limit = if seen_client {
                    Duration::from_secs(15)
                } else {
                    Duration::from_secs(45)
                };
                if last_activity.elapsed() >= idle_limit {
                    break;
                }
                std::thread::sleep(Duration::from_millis(40));
            }
            Err(_) => {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }

    Ok(())
}

fn handle_client(mut stream: TcpStream, stop: &AtomicBool) -> Result<()> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut buf = [0u8; 4096];
    let n = stream.read(&mut buf)?;
    if n == 0 {
        return Ok(());
    }

    let req = String::from_utf8_lossy(&buf[..n]);
    let first_line = req.lines().next().unwrap_or("");
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("GET");
    let path = parts.next().unwrap_or("/");
    let body = req.split("\r\n\r\n").nth(1).unwrap_or("").trim();

    match (method, path) {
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
            let init = parse_form_param(body, "dir").unwrap_or_default();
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
            let custom_dir = parse_form_param(body, "dir");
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
        ("POST", "/api/shutdown") => {
            respond(&mut stream, "200 OK", "text/plain; charset=utf-8", "BYE")?;
            stop.store(true, Ordering::SeqCst);
        }
        _ => {
            respond(&mut stream, "404 Not Found", "text/plain; charset=utf-8", "Not found")?;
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

    // Fallback live probe before the service is installed so the user immediately sees their hardware!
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
        if svc.pawnio_installed { "Đã cài" } else { "Sẽ tự cài khi bấm Cài đặt" },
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
    Ok(())
}
