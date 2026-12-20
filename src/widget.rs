use std::cell::RefCell;
use std::ffi::c_void;
use std::fs;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::ptr;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
    CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, Ellipse, EndPaint, FillRect,
    InvalidateRect, RoundRect, SelectObject, SetBkMode, SetTextColor, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER, DT_LEFT, DT_RIGHT,
    DT_SINGLELINE, DT_VCENTER, FW_BOLD, FW_NORMAL, FW_SEMIBOLD, HDC, OUT_DEFAULT_PRECIS,
    PAINTSTRUCT, PS_SOLID, SRCCOPY, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, FindWindowW, GetCursorPos, GetMessageW, GetSystemMetrics, GetWindowRect,
    LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassW, SetForegroundWindow,
    SetLayeredWindowAttributes, SetTimer, SetWindowPos, ShowWindow, TrackPopupMenu,
    TranslateMessage, HTCAPTION, HWND_NOTOPMOST, HWND_TOPMOST, IDC_ARROW, LWA_ALPHA, MF_CHECKED,
    MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, SM_CXSCREEN, SM_CYSCREEN, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SW_SHOW, TPM_LEFTALIGN, TPM_RIGHTBUTTON, WM_CLOSE, WM_COMMAND,
    WM_CONTEXTMENU, WM_DESTROY, WM_EXITSIZEMOVE, WM_NCHITTEST, WM_PAINT, WM_RBUTTONUP, WM_TIMER,
    WNDCLASSW, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};

use crate::config::{status_path, AppConfig, TempUnit};
use crate::installer::INSTALL_EXE;
use crate::sensors::{NvidiaGpuReader, SystemMetrics};

const WIDGET_CLASS: &str = "NAPHAIOshowWidget";
const WIDGET_MUTEX: &str = r"Local\NAPH_AIOshow_Widget";
const AUTOSTART_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
const AUTOSTART_NAME: &str = "NAPH-AIOshow-Widget";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const FULL_W: i32 = 264;
const FULL_H: i32 = 108;
const COMPACT_W: i32 = 252;
const COMPACT_H: i32 = 44;

const TIMER_REFRESH: usize = 1;

const CMD_TOPMOST: usize = 1001;
const CMD_COMPACT: usize = 1002;
const CMD_OPACITY_100: usize = 1003;
const CMD_OPACITY_90: usize = 1004;
const CMD_OPACITY_75: usize = 1005;
const CMD_TOGGLE_UNIT: usize = 1006;
const CMD_OPEN_UI: usize = 1007;
const CMD_CLOSE: usize = 1008;

#[derive(Default, Clone)]
struct WidgetMetrics {
    cpu_temp_c: Option<f32>,
    cpu_load: u8,
    gpu_temp_c: Option<f32>,
    gpu_load: u8,
    ram_load: u8,
    service_fresh: bool,
}

struct WidgetState {
    cfg: AppConfig,
    metrics: WidgetMetrics,
    sys_fallback: SystemMetrics,
    gpu_fallback: Option<NvidiaGpuReader>,
}

thread_local! {
    static STATE: RefCell<Option<WidgetState>> = const { RefCell::new(None) };
}

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

pub fn is_widget_running() -> bool {
    let cls = wide_null(WIDGET_CLASS);
    let hwnd = unsafe { FindWindowW(cls.as_ptr(), ptr::null()) };
    !hwnd.is_null()
}

pub fn launch_widget() -> Result<()> {
    if is_widget_running() {
        return Ok(());
    }
    let exe = if std::path::Path::new(INSTALL_EXE).exists() {
        std::path::PathBuf::from(INSTALL_EXE)
    } else {
        std::env::current_exe().context("Cannot locate executable")?
    };
    Command::new(exe)
        .arg("--widget")
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .context("Failed to launch desktop widget")?;
    Ok(())
}

pub fn close_widget() {
    let cls = wide_null(WIDGET_CLASS);
    let hwnd = unsafe { FindWindowW(cls.as_ptr(), ptr::null()) };
    if !hwnd.is_null() {
        unsafe {
            PostMessageW(hwnd, WM_CLOSE, 0, 0);
        }
    }
}

pub fn is_widget_autostart() -> bool {
    Command::new("reg.exe")
        .args(["query", AUTOSTART_KEY, "/v", AUTOSTART_NAME])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub fn set_widget_autostart(enabled: bool) -> Result<()> {
    if enabled {
        let exe = if std::path::Path::new(INSTALL_EXE).exists() {
            INSTALL_EXE.to_string()
        } else {
            std::env::current_exe()?
                .to_string_lossy()
                .to_string()
        };
        let cmd = format!("\"{}\" --widget", exe);
        let out = Command::new("reg.exe")
            .args([
                "add",
                AUTOSTART_KEY,
                "/v",
                AUTOSTART_NAME,
                "/t",
                "REG_SZ",
                "/d",
                &cmd,
                "/f",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .context("Failed to run reg.exe")?;
        if !out.status.success() {
            bail!("Failed to enable widget autostart");
        }
    } else {
        let _ = Command::new("reg.exe")
            .args(["delete", AUTOSTART_KEY, "/v", AUTOSTART_NAME, "/f"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
    Ok(())
}

pub fn run_widget() -> Result<()> {
    // Enforce single widget instance
    let mutex_name = wide_null(WIDGET_MUTEX);
    let mutex = unsafe { CreateMutexW(ptr::null(), 0, mutex_name.as_ptr()) };
    if unsafe { GetLastError() } == 183 {
        // ERROR_ALREADY_EXISTS
        if !mutex.is_null() {
            unsafe { CloseHandle(mutex) };
        }
        return Ok(());
    }

    let mut state = WidgetState {
        cfg: AppConfig::load(),
        metrics: WidgetMetrics::default(),
        sys_fallback: SystemMetrics::new(),
        gpu_fallback: NvidiaGpuReader::try_open(),
    };
    refresh_metrics(&mut state);

    let (w, h) = widget_dimensions(&state.cfg);
    let (x, y) = clamp_position(state.cfg.widget_x, state.cfg.widget_y, w, h);
    state.cfg.widget_x = x;
    state.cfg.widget_y = y;

    let topmost = state.cfg.widget_topmost;
    let opacity = state.cfg.widget_opacity;

    STATE.with(|cell| {
        *cell.borrow_mut() = Some(state);
    });

    unsafe {
        let hinst = GetModuleHandleW(ptr::null());
        let class_name = wide_null(WIDGET_CLASS);
        let title = wide_null("NAPH-AIOshow Widget");

        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: ptr::null_mut(),
            hCursor: LoadCursorW(ptr::null_mut(), IDC_ARROW),
            hbrBackground: ptr::null_mut(),
            lpszMenuName: ptr::null(),
            lpszClassName: class_name.as_ptr(),
        };
        RegisterClassW(&wc);

        let mut ex_style = WS_EX_LAYERED | WS_EX_TOOLWINDOW;
        if topmost {
            ex_style |= WS_EX_TOPMOST;
        }

        let hwnd = CreateWindowExW(
            ex_style,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_POPUP | WS_VISIBLE,
            x,
            y,
            w,
            h,
            ptr::null_mut(),
            ptr::null_mut(),
            hinst,
            ptr::null(),
        );

        if hwnd.is_null() {
            if !mutex.is_null() {
                CloseHandle(mutex);
            }
            bail!("Failed to create desktop widget window");
        }

        // Native Windows 11 rounded corners + subtle border color
        let corner_pref: u32 = DWMWCP_ROUND as u32;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            (&corner_pref as *const u32).cast::<c_void>(),
            std::mem::size_of::<u32>() as u32,
        );
        let border_col: u32 = rgb(45, 58, 82);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR as u32,
            (&border_col as *const u32).cast::<c_void>(),
            std::mem::size_of::<u32>() as u32,
        );

        SetLayeredWindowAttributes(hwnd, 0, opacity, LWA_ALPHA);
        ShowWindow(hwnd, SW_SHOW);
        SetTimer(hwnd, TIMER_REFRESH, 1000, None);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        if !mutex.is_null() {
            CloseHandle(mutex);
        }
    }

    Ok(())
}

fn widget_dimensions(cfg: &AppConfig) -> (i32, i32) {
    if cfg.widget_compact {
        (COMPACT_W, COMPACT_H)
    } else {
        (FULL_W, FULL_H)
    }
}

fn clamp_position(x: i32, y: i32, w: i32, h: i32) -> (i32, i32) {
    let sw = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(800);
    let sh = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(600);
    let cx = x.clamp(0, (sw - w).max(0));
    let cy = y.clamp(0, (sh - h).max(0));
    (cx, cy)
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCHITTEST => HTCAPTION as LRESULT,
        WM_EXITSIZEMOVE => {
            let mut rect: RECT = std::mem::zeroed();
            if GetWindowRect(hwnd, &mut rect) != 0 {
                STATE.with(|cell| {
                    if let Some(ref mut st) = *cell.borrow_mut() {
                        st.cfg.widget_x = rect.left;
                        st.cfg.widget_y = rect.top;
                        let _ = st.cfg.save();
                    }
                });
            }
            0
        }
        WM_RBUTTONUP | WM_CONTEXTMENU => {
            show_context_menu(hwnd);
            0
        }
        WM_COMMAND => {
            let cmd = wparam & 0xFFFF;
            handle_menu_command(hwnd, cmd);
            0
        }
        WM_TIMER => {
            if wparam == TIMER_REFRESH {
                let mut resized = None;
                let mut topmost_changed = None;
                let mut opacity_changed = None;

                STATE.with(|cell| {
                    if let Some(ref mut st) = *cell.borrow_mut() {
                        let old_compact = st.cfg.widget_compact;
                        let old_topmost = st.cfg.widget_topmost;
                        let old_opacity = st.cfg.widget_opacity;
                        let old_x = st.cfg.widget_x;
                        let old_y = st.cfg.widget_y;

                        let mut reloaded = AppConfig::load();
                        reloaded.widget_x = old_x;
                        reloaded.widget_y = old_y;
                        st.cfg = reloaded;

                        if st.cfg.widget_compact != old_compact {
                            resized = Some(widget_dimensions(&st.cfg));
                        }
                        if st.cfg.widget_topmost != old_topmost {
                            topmost_changed = Some(st.cfg.widget_topmost);
                        }
                        if st.cfg.widget_opacity != old_opacity {
                            opacity_changed = Some(st.cfg.widget_opacity);
                        }

                        refresh_metrics(st);
                    }
                });

                if let Some((w, h)) = resized {
                    SetWindowPos(hwnd, ptr::null_mut(), 0, 0, w, h, SWP_NOMOVE | SWP_NOACTIVATE);
                }
                if let Some(tm) = topmost_changed {
                    let z = if tm { HWND_TOPMOST } else { HWND_NOTOPMOST };
                    SetWindowPos(hwnd, z, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                }
                if let Some(op) = opacity_changed {
                    SetLayeredWindowAttributes(hwnd, 0, op, LWA_ALPHA);
                }
                InvalidateRect(hwnd, ptr::null(), 0);
            }
            0
        }
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            paint_widget(hwnd, hdc);
            EndPaint(hwnd, &ps);
            0
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn show_context_menu(hwnd: HWND) {
    let (topmost, compact, opacity, unit) = STATE.with(|cell| {
        if let Some(ref st) = *cell.borrow() {
            (
                st.cfg.widget_topmost,
                st.cfg.widget_compact,
                st.cfg.widget_opacity,
                st.cfg.unit,
            )
        } else {
            (true, false, 235, TempUnit::Celsius)
        }
    });

    let menu = CreatePopupMenu();
    if menu.is_null() {
        return;
    }

    let add_item = |id: usize, label: &str, checked: bool| {
        let w = wide_null(label);
        let flags = MF_STRING | if checked { MF_CHECKED } else { MF_UNCHECKED };
        AppendMenuW(menu, flags, id, w.as_ptr());
    };

    add_item(CMD_TOPMOST, "Ghim trên cùng (Always on Top)", topmost);
    add_item(CMD_COMPACT, "Chế độ thu gọn (Compact)", compact);
    AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
    add_item(CMD_OPACITY_100, "Độ mờ: 100% (Rõ nét)", opacity >= 250);
    add_item(CMD_OPACITY_90, "Độ mờ: 92% (Mặc định)", (220..250).contains(&opacity));
    add_item(CMD_OPACITY_75, "Độ mờ: 75% (Trong suốt)", opacity < 220);
    AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
    let unit_label = if unit == TempUnit::Celsius {
        "Đổi đơn vị sang °F"
    } else {
        "Đổi đơn vị sang °C"
    };
    add_item(CMD_TOGGLE_UNIT, unit_label, false);
    add_item(CMD_OPEN_UI, "Mở bảng điều khiển NAPH-AIOshow", false);
    AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
    add_item(CMD_CLOSE, "Đóng Widget", false);

    let mut pt = POINT { x: 0, y: 0 };
    GetCursorPos(&mut pt);
    SetForegroundWindow(hwnd);
    TrackPopupMenu(
        menu,
        TPM_LEFTALIGN | TPM_RIGHTBUTTON,
        pt.x,
        pt.y,
        0,
        hwnd,
        ptr::null(),
    );
    DestroyMenu(menu);
}

unsafe fn handle_menu_command(hwnd: HWND, cmd: usize) {
    match cmd {
        CMD_TOPMOST => {
            let mut new_tm = true;
            STATE.with(|cell| {
                if let Some(ref mut st) = *cell.borrow_mut() {
                    st.cfg.widget_topmost = !st.cfg.widget_topmost;
                    new_tm = st.cfg.widget_topmost;
                    let _ = st.cfg.save();
                }
            });
            let z = if new_tm { HWND_TOPMOST } else { HWND_NOTOPMOST };
            SetWindowPos(hwnd, z, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
        CMD_COMPACT => {
            let mut dims = (FULL_W, FULL_H);
            STATE.with(|cell| {
                if let Some(ref mut st) = *cell.borrow_mut() {
                    st.cfg.widget_compact = !st.cfg.widget_compact;
                    dims = widget_dimensions(&st.cfg);
                    let _ = st.cfg.save();
                }
            });
            SetWindowPos(hwnd, ptr::null_mut(), 0, 0, dims.0, dims.1, SWP_NOMOVE | SWP_NOACTIVATE);
            InvalidateRect(hwnd, ptr::null(), 0);
        }
        CMD_OPACITY_100 | CMD_OPACITY_90 | CMD_OPACITY_75 => {
            let op = match cmd {
                CMD_OPACITY_100 => 255,
                CMD_OPACITY_90 => 235,
                _ => 192,
            };
            STATE.with(|cell| {
                if let Some(ref mut st) = *cell.borrow_mut() {
                    st.cfg.widget_opacity = op;
                    let _ = st.cfg.save();
                }
            });
            SetLayeredWindowAttributes(hwnd, 0, op, LWA_ALPHA);
        }
        CMD_TOGGLE_UNIT => {
            STATE.with(|cell| {
                if let Some(ref mut st) = *cell.borrow_mut() {
                    st.cfg.unit = if st.cfg.unit == TempUnit::Celsius {
                        TempUnit::Fahrenheit
                    } else {
                        TempUnit::Celsius
                    };
                    let _ = st.cfg.save();
                }
            });
            InvalidateRect(hwnd, ptr::null(), 0);
        }
        CMD_OPEN_UI => {
            if let Ok(exe) = std::env::current_exe() {
                let _ = Command::new(exe)
                    .arg("--ui")
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn();
            }
        }
        CMD_CLOSE => {
            PostMessageW(hwnd, WM_CLOSE, 0, 0);
        }
        _ => {}
    }
}

unsafe fn paint_widget(hwnd: HWND, hdc: HDC) {
    let mut rect: RECT = std::mem::zeroed();
    GetWindowRect(hwnd, &mut rect);
    let w = (rect.right - rect.left).max(1);
    let h = (rect.bottom - rect.top).max(1);

    // Off-screen double buffer for zero flicker
    let mem_dc = CreateCompatibleDC(hdc);
    let bmp = CreateCompatibleBitmap(hdc, w, h);
    let old_bmp = SelectObject(mem_dc, bmp);

    let bg_brush = CreateSolidBrush(rgb(15, 19, 28));
    let full_rect = RECT {
        left: 0,
        top: 0,
        right: w,
        bottom: h,
    };
    FillRect(mem_dc, &full_rect, bg_brush);
    DeleteObject(bg_brush);

    let (cfg, metrics) = STATE.with(|cell| {
        if let Some(ref st) = *cell.borrow() {
            (st.cfg.clone(), st.metrics.clone())
        } else {
            (AppConfig::default(), WidgetMetrics::default())
        }
    });

    SetBkMode(mem_dc, TRANSPARENT as i32);

    let accent = temp_color(metrics.cpu_temp_c);
    let unit_s = cfg.unit.as_str();
    let cpu_str = metrics
        .cpu_temp_c
        .map(|t| format!("{:.0}°{}", cfg.unit.convert(t), unit_s))
        .unwrap_or_else(|| "--".to_string());
    let gpu_str = metrics
        .gpu_temp_c
        .map(|t| format!("{:.0}°{}", cfg.unit.convert(t), unit_s))
        .unwrap_or_else(|| "--".to_string());
    let ram_str = format!("{}%", metrics.ram_load);

    if cfg.widget_compact {
        // Compact pill layout: ● CPU 64°C   GPU 41°C   RAM 48%
        draw_dot(mem_dc, 14, h / 2, 4, accent);

        let f_label = make_font(12, FW_SEMIBOLD as i32);
        let f_val = make_font(16, FW_BOLD as i32);

        draw_text(mem_dc, f_label, rgb(148, 163, 184), 26, 0, 56, h, "CPU", DT_LEFT | DT_VCENTER | DT_SINGLELINE);
        draw_text(mem_dc, f_val, accent, 54, 0, 102, h, &cpu_str, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

        draw_text(mem_dc, f_label, rgb(148, 163, 184), 104, 0, 134, h, "GPU", DT_LEFT | DT_VCENTER | DT_SINGLELINE);
        draw_text(mem_dc, f_val, rgb(52, 211, 153), 133, 0, 180, h, &gpu_str, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

        draw_text(mem_dc, f_label, rgb(148, 163, 184), 182, 0, 212, h, "RAM", DT_LEFT | DT_VCENTER | DT_SINGLELINE);
        draw_text(mem_dc, f_val, rgb(192, 132, 252), 212, 0, w - 6, h, &ram_str, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

        DeleteObject(f_label);
        DeleteObject(f_val);
    } else {
        // Full 3-column card layout
        let f_title = make_font(12, FW_SEMIBOLD as i32);
        let f_sub = make_font(11, FW_NORMAL as i32);
        let f_num = make_font(22, FW_BOLD as i32);

        // Header row
        draw_dot(mem_dc, 16, 17, 4, accent);
        draw_text(mem_dc, f_title, rgb(226, 232, 240), 26, 7, 160, 26, "NAPH-AIOshow", DT_LEFT | DT_VCENTER | DT_SINGLELINE);
        let badge = if metrics.service_fresh { "LIVE" } else { "IDLE" };
        let badge_col = if metrics.service_fresh { rgb(56, 189, 248) } else { rgb(245, 158, 11) };
        draw_text(mem_dc, f_sub, badge_col, w - 64, 7, w - 12, 26, badge, DT_RIGHT | DT_VCENTER | DT_SINGLELINE);

        // Subtle divider line
        let div_brush = CreateSolidBrush(rgb(35, 43, 59));
        let div_rect = RECT { left: 12, top: 30, right: w - 12, bottom: 31 };
        FillRect(mem_dc, &div_rect, div_brush);
        DeleteObject(div_brush);

        // 3 metric boxes
        let cols = [
            ("CPU", cpu_str.as_str(), format!("{}%", metrics.cpu_load), accent, metrics.cpu_load),
            ("GPU", gpu_str.as_str(), format!("{}%", metrics.gpu_load), rgb(52, 211, 153), metrics.gpu_load),
            ("RAM", ram_str.as_str(), "MEM".to_string(), rgb(192, 132, 252), metrics.ram_load),
        ];

        let pad = 10;
        let gap = 7;
        let col_w = (w - pad * 2 - gap * 2) / 3;
        let top = 38;
        let box_h = h - top - 10;

        for (idx, (lbl, val, sub, col, pct)) in cols.iter().enumerate() {
            let x0 = pad + (idx as i32) * (col_w + gap);
            let x1 = x0 + col_w;
            let y0 = top;
            let y1 = top + box_h;

            draw_round_box(mem_dc, x0, y0, x1, y1, 8, rgb(21, 27, 40), rgb(35, 43, 59));
            draw_text(mem_dc, f_sub, rgb(148, 163, 184), x0 + 6, y0 + 5, x1 - 6, y0 + 18, lbl, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
            draw_text(mem_dc, f_sub, rgb(148, 163, 184), x0 + 6, y0 + 5, x1 - 6, y0 + 18, sub, DT_RIGHT | DT_VCENTER | DT_SINGLELINE);
            draw_text(mem_dc, f_num, *col, x0 + 2, y0 + 20, x1 - 2, y0 + 45, val, DT_CENTER | DT_VCENTER | DT_SINGLELINE);

            // Mini progress bar at bottom of card
            let bar_y0 = y1 - 9;
            let bar_y1 = y1 - 5;
            let bar_x0 = x0 + 7;
            let bar_x1 = x1 - 7;
            let track_br = CreateSolidBrush(rgb(35, 43, 59));
            let track_rc = RECT { left: bar_x0, top: bar_y0, right: bar_x1, bottom: bar_y1 };
            FillRect(mem_dc, &track_rc, track_br);
            DeleteObject(track_br);

            let fill_w = (((bar_x1 - bar_x0) as f32) * ((*pct as f32).clamp(0.0, 100.0) / 100.0)) as i32;
            if fill_w > 0 {
                let fill_br = CreateSolidBrush(*col);
                let fill_rc = RECT { left: bar_x0, top: bar_y0, right: bar_x0 + fill_w, bottom: bar_y1 };
                FillRect(mem_dc, &fill_rc, fill_br);
                DeleteObject(fill_br);
            }
        }

        DeleteObject(f_title);
        DeleteObject(f_sub);
        DeleteObject(f_num);
    }

    BitBlt(hdc, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);
    SelectObject(mem_dc, old_bmp);
    DeleteObject(bmp);
    DeleteDC(mem_dc);
}

fn temp_color(temp_c: Option<f32>) -> u32 {
    match temp_c {
        Some(t) if t >= 82.0 => rgb(248, 113, 113), // soft red
        Some(t) if t >= 68.0 => rgb(251, 191, 36),  // warm amber
        Some(_) => rgb(56, 189, 248),               // sky cyan
        None => rgb(148, 163, 184),
    }
}

unsafe fn make_font(height: i32, weight: i32) -> *mut c_void {
    let face = wide_null("Segoe UI");
    CreateFontW(
        -height,
        0,
        0,
        0,
        weight,
        0,
        0,
        0,
        DEFAULT_CHARSET as u32,
        OUT_DEFAULT_PRECIS as u32,
        CLIP_DEFAULT_PRECIS as u32,
        CLEARTYPE_QUALITY as u32,
        DEFAULT_PITCH as u32,
        face.as_ptr(),
    )
}

unsafe fn draw_text(
    hdc: HDC,
    font: *mut c_void,
    color: u32,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    text: &str,
    flags: u32,
) {
    let old_font = SelectObject(hdc, font);
    SetTextColor(hdc, color);
    let mut rc = RECT { left, top, right, bottom };
    let w = wide_null(text);
    DrawTextW(hdc, w.as_ptr(), (w.len() - 1) as i32, &mut rc, flags);
    SelectObject(hdc, old_font);
}

unsafe fn draw_dot(hdc: HDC, cx: i32, cy: i32, r: i32, color: u32) {
    let br = CreateSolidBrush(color);
    let pen = CreatePen(PS_SOLID, 1, color);
    let old_br = SelectObject(hdc, br);
    let old_pen = SelectObject(hdc, pen);
    Ellipse(hdc, cx - r, cy - r, cx + r, cy + r);
    SelectObject(hdc, old_br);
    SelectObject(hdc, old_pen);
    DeleteObject(br);
    DeleteObject(pen);
}

unsafe fn draw_round_box(
    hdc: HDC,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    radius: i32,
    fill: u32,
    stroke: u32,
) {
    let br = CreateSolidBrush(fill);
    let pen = CreatePen(PS_SOLID, 1, stroke);
    let old_br = SelectObject(hdc, br);
    let old_pen = SelectObject(hdc, pen);
    RoundRect(hdc, left, top, right, bottom, radius, radius);
    SelectObject(hdc, old_br);
    SelectObject(hdc, old_pen);
    DeleteObject(br);
    DeleteObject(pen);
}

fn refresh_metrics(st: &mut WidgetState) {
    if let Ok(raw) = fs::read_to_string(status_path()) {
        let now_sec = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let updated = extract_json_u64(&raw, "updated_unix").unwrap_or(0);
        if now_sec.saturating_sub(updated) <= 6 {
            st.metrics = WidgetMetrics {
                cpu_temp_c: extract_json_f32(&raw, "cpu_temp_c"),
                cpu_load: extract_json_u64(&raw, "cpu_load").unwrap_or(0).min(100) as u8,
                gpu_temp_c: extract_json_f32(&raw, "gpu_temp_c"),
                gpu_load: extract_json_u64(&raw, "gpu_load").unwrap_or(0).min(100) as u8,
                ram_load: extract_json_u64(&raw, "ram_load").unwrap_or(0).min(100) as u8,
                service_fresh: true,
            };
            return;
        }
    }

    // Fallback when service isn't running yet: still show live CPU %, GPU temp/load, RAM %
    let (gt, gl) = st
        .gpu_fallback
        .as_ref()
        .map(|g| g.read())
        .unwrap_or((None, 0));
    st.metrics = WidgetMetrics {
        cpu_temp_c: None,
        cpu_load: st.sys_fallback.read_cpu_load(),
        gpu_temp_c: gt,
        gpu_load: gl,
        ram_load: SystemMetrics::read_ram_load(),
        service_fresh: false,
    };
}

fn extract_json_raw<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{}\":", key);
    let start = json.find(&needle)? + needle.len();
    let rest = json[start..].trim_start();
    let end = rest.find([',', '}', '\n', '\r']).unwrap_or(rest.len());
    Some(rest[..end].trim())
}

fn extract_json_f32(json: &str, key: &str) -> Option<f32> {
    let v = extract_json_raw(json, key)?;
    if v == "null" {
        None
    } else {
        v.parse::<f32>().ok()
    }
}

fn extract_json_u64(json: &str, key: &str) -> Option<u64> {
    let v = extract_json_raw(json, key)?;
    v.parse::<u64>().ok()
}
