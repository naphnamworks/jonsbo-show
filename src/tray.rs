use std::cell::RefCell;
use std::fs;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::ptr;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu,
    DestroyWindow, DispatchMessageW, FindWindowW, GetCursorPos, GetMessageW, LoadIconW,
    LoadImageW, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW,
    SetForegroundWindow, SetTimer, TrackPopupMenu, TranslateMessage, HICON, IDI_APPLICATION,
    IMAGE_ICON, LR_DEFAULTCOLOR, MF_CHECKED, MF_GRAYED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED,
    MSG, TPM_LEFTALIGN, TPM_RIGHTBUTTON, WM_APP, WM_CLOSE, WM_COMMAND, WM_DESTROY,
    WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_RBUTTONUP, WM_TIMER, WNDCLASSW,
};

use crate::config::{status_path, AppConfig, TempUnit};
use crate::installer::INSTALL_EXE;
use crate::widget;

const TRAY_CLASS: &str = "NAPHAIOshowTray";
const TRAY_MUTEX: &str = r"Local\NAPH_AIOshow_Tray";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const WM_TRAYICON: u32 = WM_APP + 1;
const TRAY_UID: u32 = 1;
const TIMER_TOOLTIP: usize = 2;

const CMD_OPEN_UI: usize = 2001;
const CMD_TOGGLE_WIDGET: usize = 2002;
const CMD_TOGGLE_UNIT: usize = 2003;
const CMD_EXIT_TRAY: usize = 2004;

struct TrayState {
    hicon: HICON,
    taskbar_created_msg: u32,
    header_text: String,
    tooltip: String,
}

thread_local! {
    static TRAY_STATE: RefCell<Option<TrayState>> = const { RefCell::new(None) };
}

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn is_tray_running() -> bool {
    let cls = wide_null(TRAY_CLASS);
    let hwnd = unsafe { FindWindowW(cls.as_ptr(), ptr::null()) };
    !hwnd.is_null()
}

pub fn launch_tray() -> Result<()> {
    if is_tray_running() {
        return Ok(());
    }
    let exe = if std::path::Path::new(INSTALL_EXE).exists() {
        std::path::PathBuf::from(INSTALL_EXE)
    } else {
        std::env::current_exe().context("Cannot locate executable")?
    };
    Command::new(exe)
        .arg("--tray")
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .context("Failed to launch system tray")?;
    Ok(())
}

pub fn close_tray() {
    let cls = wide_null(TRAY_CLASS);
    let hwnd = unsafe { FindWindowW(cls.as_ptr(), ptr::null()) };
    if !hwnd.is_null() {
        unsafe {
            PostMessageW(hwnd, WM_CLOSE, 0, 0);
        }
    }
}

pub fn run_tray() -> Result<()> {
    let mutex_name = wide_null(TRAY_MUTEX);
    let mutex = unsafe { CreateMutexW(ptr::null(), 0, mutex_name.as_ptr()) };
    if unsafe { GetLastError() } == 183 {
        if !mutex.is_null() {
            unsafe { CloseHandle(mutex) };
        }
        return Ok(());
    }

    unsafe {
        let hinst = GetModuleHandleW(ptr::null());
        let class_name = wide_null(TRAY_CLASS);
        let title = wide_null("NAPH-AIOshow Tray");

        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(tray_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: ptr::null_mut(),
            hCursor: ptr::null_mut(),
            hbrBackground: ptr::null_mut(),
            lpszMenuName: ptr::null(),
            lpszClassName: class_name.as_ptr(),
        };
        RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            hinst,
            ptr::null(),
        );
        if hwnd.is_null() {
            if !mutex.is_null() {
                CloseHandle(mutex);
            }
            bail!("Failed to create hidden tray window");
        }

        // Load our embedded custom ARGB infinity-mirror icon (Resource ID = 1)
        let mut hicon = LoadImageW(
            hinst,
            1usize as *const u16,
            IMAGE_ICON,
            32,
            32,
            LR_DEFAULTCOLOR,
        ) as HICON;
        if hicon.is_null() {
            hicon = LoadIconW(ptr::null_mut(), IDI_APPLICATION);
        }

        let tb_msg_name = wide_null("TaskbarCreated");
        let taskbar_created_msg = RegisterWindowMessageW(tb_msg_name.as_ptr());

        let (header_text, tooltip) = read_summary_strings();
        TRAY_STATE.with(|cell| {
            *cell.borrow_mut() = Some(TrayState {
                hicon,
                taskbar_created_msg,
                header_text,
                tooltip: tooltip.clone(),
            });
        });

        add_or_update_tray_icon(hwnd, hicon, &tooltip, true);
        SetTimer(hwnd, TIMER_TOOLTIP, 2000, None);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // Cleanup tray icon & icon handle
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = TRAY_UID;
        Shell_NotifyIconW(NIM_DELETE, &nid);

        TRAY_STATE.with(|cell| {
            if let Some(st) = cell.borrow_mut().take() {
                if !st.hicon.is_null() {
                    DestroyIcon(st.hicon);
                }
            }
        });

        if !mutex.is_null() {
            CloseHandle(mutex);
        }
    }

    Ok(())
}

unsafe fn add_or_update_tray_icon(hwnd: HWND, hicon: HICON, tooltip: &str, add: bool) {
    let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = TRAY_UID;
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = WM_TRAYICON;
    nid.hIcon = hicon;

    let wtip: Vec<u16> = tooltip.encode_utf16().take(127).collect();
    for (i, &ch) in wtip.iter().enumerate() {
        nid.szTip[i] = ch;
    }

    Shell_NotifyIconW(if add { NIM_ADD } else { NIM_MODIFY }, &nid);
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Re-add tray icon automatically if Windows Explorer restarts
    let tb_msg = TRAY_STATE.with(|c| c.borrow().as_ref().map(|s| s.taskbar_created_msg).unwrap_or(0));
    if tb_msg != 0 && msg == tb_msg {
        TRAY_STATE.with(|c| {
            if let Some(ref st) = *c.borrow() {
                add_or_update_tray_icon(hwnd, st.hicon, &st.tooltip, true);
            }
        });
        return 0;
    }

    match msg {
        WM_TRAYICON => {
            let ev = (lparam & 0xFFFF) as u32;
            match ev {
                WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                    open_control_panel();
                }
                WM_RBUTTONUP => {
                    show_tray_menu(hwnd);
                }
                _ => {}
            }
            0
        }
        WM_COMMAND => {
            let cmd = wparam & 0xFFFF;
            match cmd {
                CMD_OPEN_UI => open_control_panel(),
                CMD_TOGGLE_WIDGET => {
                    if widget::is_widget_running() {
                        widget::close_widget();
                    } else {
                        let _ = widget::launch_widget();
                    }
                }
                CMD_TOGGLE_UNIT => {
                    let mut cfg = AppConfig::load();
                    cfg.unit = if cfg.unit == TempUnit::Celsius {
                        TempUnit::Fahrenheit
                    } else {
                        TempUnit::Celsius
                    };
                    let _ = cfg.save();
                }
                CMD_EXIT_TRAY => {
                    PostMessageW(hwnd, WM_CLOSE, 0, 0);
                }
                _ => {}
            }
            0
        }
        WM_TIMER => {
            if wparam == TIMER_TOOLTIP {
                let (header, tip) = read_summary_strings();
                TRAY_STATE.with(|cell| {
                    if let Some(ref mut st) = *cell.borrow_mut() {
                        st.header_text = header;
                        if st.tooltip != tip {
                            st.tooltip = tip.clone();
                            add_or_update_tray_icon(hwnd, st.hicon, &tip, false);
                        }
                    }
                });
            }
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

unsafe fn show_tray_menu(hwnd: HWND) {
    let header = TRAY_STATE.with(|c| {
        c.borrow()
            .as_ref()
            .map(|s| s.header_text.clone())
            .unwrap_or_else(|| "NAPH-AIOshow".to_string())
    });
    let cfg = AppConfig::load();
    let w_on = widget::is_widget_running();

    let menu = CreatePopupMenu();
    if menu.is_null() {
        return;
    }

    let w_hdr = wide_null(&header);
    AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, w_hdr.as_ptr());
    AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());

    let w_open = wide_null("Mở bảng điều khiển NAPH-AIOshow");
    AppendMenuW(menu, MF_STRING, CMD_OPEN_UI, w_open.as_ptr());

    let w_wid = wide_null("Hiển thị Widget màn hình");
    AppendMenuW(
        menu,
        MF_STRING | if w_on { MF_CHECKED } else { MF_UNCHECKED },
        CMD_TOGGLE_WIDGET,
        w_wid.as_ptr(),
    );

    let unit_str = if cfg.unit == TempUnit::Celsius {
        "Đổi đơn vị sang °F"
    } else {
        "Đổi đơn vị sang °C"
    };
    let w_unit = wide_null(unit_str);
    AppendMenuW(menu, MF_STRING, CMD_TOGGLE_UNIT, w_unit.as_ptr());

    AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());

    let w_exit = wide_null("Ẩn Icon khay (Service vẫn chạy ngầm)");
    AppendMenuW(menu, MF_STRING, CMD_EXIT_TRAY, w_exit.as_ptr());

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

fn open_control_panel() {
    let exe = if std::path::Path::new(INSTALL_EXE).exists() {
        std::path::PathBuf::from(INSTALL_EXE)
    } else {
        match std::env::current_exe() {
            Ok(p) => p,
            Err(_) => return,
        }
    };
    let _ = Command::new(exe)
        .arg("--ui")
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

fn read_summary_strings() -> (String, String) {
    let cfg = AppConfig::load();
    let unit = cfg.unit.as_str();

    if let Ok(raw) = fs::read_to_string(status_path()) {
        let now_sec = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let updated = extract_u64(&raw, "updated_unix").unwrap_or(0);
        if now_sec.saturating_sub(updated) <= 6 {
            let cpu = extract_f32(&raw, "cpu_temp_c")
                .map(|t| format!("{:.0}°{}", cfg.unit.convert(t), unit))
                .unwrap_or_else(|| "--".to_string());
            let gpu = extract_f32(&raw, "gpu_temp_c")
                .map(|t| format!("{:.0}°{}", cfg.unit.convert(t), unit))
                .unwrap_or_else(|| "--".to_string());
            let ram = extract_u64(&raw, "ram_load").unwrap_or(0);

            let header = format!("NAPH-AIOshow · CPU {} · GPU {}", cpu, gpu);
            let tip = format!("NAPH-AIOshow\nCPU: {} | GPU: {} | RAM: {}%", cpu, gpu, ram);
            return (header, tip);
        }
    }

    (
        "NAPH-AIOshow (Đang chờ Service)".to_string(),
        "NAPH-AIOshow — Nhấn để mở bảng điều khiển".to_string(),
    )
}

fn extract_raw<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{}\":", key);
    let start = json.find(&needle)? + needle.len();
    let rest = json[start..].trim_start();
    let end = rest.find([',', '}', '\n', '\r']).unwrap_or(rest.len());
    Some(rest[..end].trim())
}

fn extract_f32(json: &str, key: &str) -> Option<f32> {
    let v = extract_raw(json, key)?;
    if v == "null" { None } else { v.parse::<f32>().ok() }
}

fn extract_u64(json: &str, key: &str) -> Option<u64> {
    extract_raw(json, key)?.parse::<u64>().ok()
}
