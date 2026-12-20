use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr;
use std::thread;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWNORMAL};

use crate::config::{data_dir, install_state_path};
use crate::service::SERVICE_NAME;

pub const INSTALL_DIR: &str = r"C:\Program Files\NAPH-AIOshow";
pub const INSTALL_EXE: &str = r"C:\Program Files\NAPH-AIOshow\NAPH-AIOshow.exe";
const DISPLAY_NAME: &str = "NAPH-AIOshow (Jonsbo Digital Display)";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone)]
pub struct ServiceProbe {
    pub service_installed: bool,
    pub service_running: bool,
    pub pawnio_installed: bool,
    pub install_message: String,
}

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn run_hidden(program: &str, args: &[&str]) -> Result<(i32, String)> {
    let output = Command::new(program)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .with_context(|| format!("Failed to execute {}", program))?;
    let code = output.status.code().unwrap_or(-1);
    let mut text = String::from_utf8_lossy(&output.stdout).to_string();
    let err = String::from_utf8_lossy(&output.stderr);
    if !err.trim().is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&err);
    }
    Ok((code, text))
}

pub fn probe_service_state() -> ServiceProbe {
    let (svc_code, svc_out) = run_hidden("sc.exe", &["query", SERVICE_NAME]).unwrap_or((-1, String::new()));
    let service_installed = svc_code == 0;
    let service_running = service_installed && svc_out.contains("RUNNING");

    let (pawn_code, _) = run_hidden("sc.exe", &["query", "PawnIO"]).unwrap_or((-1, String::new()));
    let pawnio_installed = pawn_code == 0;

    let install_message = fs::read_to_string(install_state_path()).unwrap_or_default();

    ServiceProbe {
        service_installed,
        service_running,
        pawnio_installed,
        install_message: install_message.trim().to_string(),
    }
}

pub fn launch_elevated(arg: &str, show_window: bool) -> Result<()> {
    let exe = std::env::current_exe().context("Cannot determine current executable path")?;
    let exe_str = exe.to_string_lossy();

    let verb = wide_null("runas");
    let file = wide_null(&exe_str);
    let params = wide_null(arg);

    let show = if show_window { SW_SHOWNORMAL } else { SW_HIDE };
    let res = unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            params.as_ptr(),
            ptr::null(),
            show,
        )
    } as isize;

    if res <= 32 {
        bail!(
            "Không thể xin quyền Administrator (UAC bị hủy hoặc lỗi mã {}).",
            res
        );
    }
    Ok(())
}

fn set_install_status(msg: &str) {
    let _ = fs::create_dir_all(data_dir());
    let _ = fs::write(install_state_path(), msg);
}

pub fn run_install_elevated() -> Result<()> {
    set_install_status("PROGRESS: Đang chuẩn bị cài đặt NAPH-AIOshow...");

    let res = do_install();
    match &res {
        Ok(()) => set_install_status("OK: Cài đặt thành công! Service NAPH-AIOshow đang chạy ngầm."),
        Err(e) => set_install_status(&format!("ERROR: {:#}", e)),
    }
    res
}

fn do_install() -> Result<()> {
    // 1. Clean up legacy NAPHShow0c prototype service if present
    let (leg_code, _) = run_hidden("sc.exe", &["query", "NAPHShow0c"]).unwrap_or((-1, String::new()));
    if leg_code == 0 {
        set_install_status("PROGRESS: Đang dọn bản thử nghiệm cũ (NAPHShow0c)...");
        let _ = run_hidden("sc.exe", &["stop", "NAPHShow0c"]);
        thread::sleep(Duration::from_millis(500));
        let _ = run_hidden("sc.exe", &["delete", "NAPHShow0c"]);
        let _ = fs::remove_dir_all(r"C:\Program Files\NAPH-Show0c");
    }

    // 2. Ensure PawnIO driver is installed
    let (pawn_code, pawn_out) = run_hidden("sc.exe", &["query", "PawnIO"]).unwrap_or((-1, String::new()));
    if pawn_code != 0 {
        set_install_status("PROGRESS: Đang cài driver PawnIO qua winget (mất vài giây)...");
        let (wg_code, wg_out) = run_hidden(
            "winget",
            &[
                "install",
                "--id",
                "namazso.PawnIO",
                "--exact",
                "--accept-package-agreements",
                "--accept-source-agreements",
            ],
        )?;
        let (recheck, _) = run_hidden("sc.exe", &["query", "PawnIO"]).unwrap_or((-1, String::new()));
        if recheck != 0 {
            bail!(
                "Chưa cài được driver PawnIO (winget exit {}). Hãy tải cài thủ công từ https://pawnio.eu/ rồi bấm Cài đặt lại.\n{}",
                wg_code,
                wg_out.trim()
            );
        }
    } else if !pawn_out.contains("RUNNING") {
        let _ = run_hidden("sc.exe", &["start", "PawnIO"]);
    }

    // 3. Stop & delete existing NAPHAIOshow service if present (and close running tray/widget/old installed procs)
    crate::tray::close_tray();
    crate::widget::close_widget();
    let (cur_code, _) = run_hidden("sc.exe", &["query", SERVICE_NAME]).unwrap_or((-1, String::new()));
    if cur_code == 0 {
        set_install_status("PROGRESS: Đang cập nhật Windows Service NAPHAIOshow...");
        let _ = run_hidden("sc.exe", &["stop", SERVICE_NAME]);
        thread::sleep(Duration::from_millis(600));
        let _ = run_hidden("sc.exe", &["delete", SERVICE_NAME]);
        thread::sleep(Duration::from_millis(600));
    }

    // Kill any leftover older process running from INSTALL_DIR (except ourselves) so overwrite never fails
    let my_pid = std::process::id();
    let ps_kill = format!(
        "Get-Process | Where-Object {{ $_.Id -ne {pid} -and $_.Path -like 'C:\\Program Files\\NAPH-AIOshow\\*' }} | Stop-Process -Force -ErrorAction SilentlyContinue",
        pid = my_pid
    );
    let _ = run_hidden("powershell.exe", &["-NoProfile", "-Command", &ps_kill]);
    thread::sleep(Duration::from_millis(300));

    // Delete old file before copy so NTFS updates filename casing from naph-aioshow.exe -> NAPH-AIOshow.exe
    let current_exe = std::env::current_exe().context("Cannot locate current exe")?;
    let target_exe = PathBuf::from(INSTALL_EXE);
    if !same_path(&current_exe, &target_exe) {
        let _ = fs::remove_file(&target_exe);
    }

    // 4. Copy binary to C:\Program Files\NAPH-AIOshow\NAPH-AIOshow.exe
    set_install_status("PROGRESS: Đang sao chép NAPH-AIOshow.exe vào Program Files...");
    fs::create_dir_all(INSTALL_DIR).context("Failed to create Program Files\\NAPH-AIOshow")?;

    if !same_path(&current_exe, &target_exe) {
        // Retry copy briefly in case old service process is releasing file lock
        let mut copied = false;
        let mut last_err = None;
        for _ in 0..8 {
            match fs::copy(&current_exe, &target_exe) {
                Ok(_) => {
                    copied = true;
                    break;
                }
                Err(e) => {
                    last_err = Some(e);
                    thread::sleep(Duration::from_millis(250));
                }
            }
        }
        if !copied {
            return Err(anyhow!(
                "Không thể copy file vào {}: {:?}",
                INSTALL_EXE,
                last_err
            ));
        }
    }

    // 5. Prepare shared ProgramData folder writable by standard Users (so UI needs zero UAC)
    let ddir = data_dir();
    fs::create_dir_all(&ddir)?;
    let ddir_str = ddir.to_string_lossy().to_string();
    let _ = run_hidden("icacls.exe", &[&ddir_str, "/grant", "*S-1-5-32-545:(OI)(CI)M", "/Q"]);

    // 6. Register and start Windows Service (explicit --service flag)
    set_install_status("PROGRESS: Đang đăng ký & khởi chạy Windows Service...");
    let bin_path = format!("\"{}\" --service", INSTALL_EXE);
    let (create_code, create_out) = run_hidden(
        "sc.exe",
        &[
            "create",
            SERVICE_NAME,
            "binPath=",
            &bin_path,
            "start=",
            "auto",
            "DisplayName=",
            DISPLAY_NAME,
            "depend=",
            "PawnIO",
        ],
    )?;
    if create_code != 0 {
        bail!("sc.exe create lỗi (code {}): {}", create_code, create_out.trim());
    }

    let _ = run_hidden(
        "sc.exe",
        &[
            "description",
            SERVICE_NAME,
            "Ultra-lightweight Rust service displaying AMD/Intel CPU & NVIDIA GPU telemetry on Jonsbo/Ocypus/Ruituo USB HID digital displays.",
        ],
    );
    let _ = run_hidden(
        "sc.exe",
        &[
            "failure",
            SERVICE_NAME,
            "reset=",
            "86400",
            "actions=",
            "restart/5000/restart/5000/restart/10000",
        ],
    );

    let (start_code, start_out) = run_hidden("sc.exe", &["start", SERVICE_NAME])?;
    if start_code != 0 {
        bail!("Không thể khởi chạy Service (code {}): {}", start_code, start_out.trim());
    }

    // 7. Create Start Menu shortcut + Tray auto-start (no UAC) + Add/Remove Programs registration
    set_install_status("PROGRESS: Đang tạo lối tắt Start Menu, Icon khay & đăng ký ứng dụng...");
    let ps_finish = format!(
        r#"
$ErrorActionPreference = 'SilentlyContinue'
$ws = New-Object -ComObject WScript.Shell
$lnk = Join-Path $env:ProgramData 'Microsoft\Windows\Start Menu\Programs\NAPH-AIOshow.lnk'
$sc = $ws.CreateShortcut($lnk)
$sc.TargetPath = '{exe}'
$sc.WorkingDirectory = '{dir}'
$sc.IconLocation = '{exe},0'
$sc.Description = 'NAPH-AIOshow Control Panel'
$sc.Save()

Set-ItemProperty -Path 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Run' -Name 'NAPH-AIOshow-Tray' -Value '"{exe}" --tray'

$reg = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\NAPH-AIOshow'
New-Item -Path $reg -Force | Out-Null
Set-ItemProperty -Path $reg -Name 'DisplayName' -Value 'NAPH-AIOshow'
Set-ItemProperty -Path $reg -Name 'DisplayVersion' -Value '{ver}'
Set-ItemProperty -Path $reg -Name 'Publisher' -Value 'NAPH (naphnamworks)'
Set-ItemProperty -Path $reg -Name 'InstallLocation' -Value '{dir}'
Set-ItemProperty -Path $reg -Name 'DisplayIcon' -Value '{exe},0'
Set-ItemProperty -Path $reg -Name 'UninstallString' -Value '"{exe}" --uninstall'
Set-ItemProperty -Path $reg -Name 'NoModify' -Value 1 -Type DWord
Set-ItemProperty -Path $reg -Name 'NoRepair' -Value 1 -Type DWord
"#,
        exe = INSTALL_EXE,
        dir = INSTALL_DIR,
        ver = env!("CARGO_PKG_VERSION"),
    );
    let _ = run_hidden("powershell.exe", &["-NoProfile", "-Command", &ps_finish]);

    Ok(())
}

pub fn run_uninstall_elevated() -> Result<()> {
    set_install_status("PROGRESS: Đang gỡ cài đặt NAPH-AIOshow...");
    crate::tray::close_tray();
    crate::widget::close_widget();
    let _ = crate::widget::set_widget_autostart(false);

    for name in &[SERVICE_NAME, "NAPHShow0c"] {
        let (code, _) = run_hidden("sc.exe", &["query", name]).unwrap_or((-1, String::new()));
        if code == 0 {
            let _ = run_hidden("sc.exe", &["stop", name]);
            thread::sleep(Duration::from_millis(500));
            let _ = run_hidden("sc.exe", &["delete", name]);
        }
    }

    let ps_clean = r#"
$ErrorActionPreference = 'SilentlyContinue'
$lnk = Join-Path $env:ProgramData 'Microsoft\Windows\Start Menu\Programs\NAPH-AIOshow.lnk'
if (Test-Path $lnk) { Remove-Item $lnk -Force }
Remove-ItemProperty -Path 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Run' -Name 'NAPH-AIOshow-Tray'
Remove-Item 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\NAPH-AIOshow' -Recurse -Force
if (Test-Path 'C:\Program Files\NAPH-Show0c') { Remove-Item 'C:\Program Files\NAPH-Show0c' -Recurse -Force }
"#;
    let _ = run_hidden("powershell.exe", &["-NoProfile", "-Command", ps_clean]);

    // Remove install folder (defer via cmd if running from inside INSTALL_DIR)
    let current_exe = std::env::current_exe().unwrap_or_default();
    if current_exe.starts_with(INSTALL_DIR) {
        let _ = Command::new("cmd.exe")
            .args([
                "/C",
                "ping 127.0.0.1 -n 3 >nul & rmdir /s /q \"C:\\Program Files\\NAPH-AIOshow\"",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    } else {
        let _ = fs::remove_dir_all(INSTALL_DIR);
    }

    set_install_status("UNINSTALLED: Đã gỡ bỏ hoàn toàn Service NAPH-AIOshow.");
    Ok(())
}

fn same_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
}
