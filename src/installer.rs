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

pub const DEFAULT_INSTALL_DIR: &str = r"C:\Program Files\NAPH-AIOshow";
pub const EXE_FILE_NAME: &str = "NAPH-AIOshow.exe";
const DISPLAY_NAME: &str = "NAPH-AIOshow (Jonsbo Digital Display)";
const UNINSTALL_REG_KEY: &str = r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\NAPH-AIOshow";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone)]
pub struct ServiceProbe {
    pub service_installed: bool,
    pub service_running: bool,
    pub pawnio_installed: bool,
    pub install_dir: String,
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

/// Reads the currently registered installation directory from HKLM Uninstall key,
/// or falls back to parsing `sc qc NAPHAIOshow`, or `DEFAULT_INSTALL_DIR`.
pub fn detect_install_dir() -> String {
    if let Ok((0, out)) = run_hidden("reg.exe", &["query", UNINSTALL_REG_KEY, "/v", "InstallLocation"]) {
        for line in out.lines() {
            if let Some(pos) = line.find("REG_SZ") {
                let val = line[pos + 6..].trim();
                if !val.is_empty() {
                    return normalize_dir(val);
                }
            }
        }
    }

    if let Ok((0, out)) = run_hidden("sc.exe", &["qc", SERVICE_NAME]) {
        for line in out.lines() {
            if line.contains("BINARY_PATH_NAME") {
                if let Some((_, rhs)) = line.split_once(':') {
                    let trimmed = rhs.trim();
                    let exe_path = if let Some(rest) = trimmed.strip_prefix('"') {
                        rest.split('"').next().unwrap_or("")
                    } else {
                        trimmed.split_whitespace().next().unwrap_or("")
                    };
                    if let Some(parent) = Path::new(exe_path).parent() {
                        let s = parent.to_string_lossy().trim().to_string();
                        if !s.is_empty() {
                            return normalize_dir(&s);
                        }
                    }
                }
            }
        }
    }

    DEFAULT_INSTALL_DIR.to_string()
}

pub fn installed_exe_path() -> PathBuf {
    PathBuf::from(detect_install_dir()).join(EXE_FILE_NAME)
}

/// Picks the best executable path to spawn `--tray` or `--widget`:
/// uses the installed exe if it exists and matches our own file size (so user can
/// safely delete their downloaded copy), otherwise uses `current_exe()`.
pub fn resolve_runtime_exe() -> Result<PathBuf> {
    let cur = std::env::current_exe().context("Cannot locate current executable")?;
    let inst = installed_exe_path();
    if let (Ok(cur_meta), Ok(inst_meta)) = (fs::metadata(&cur), fs::metadata(&inst)) {
        if cur_meta.len() == inst_meta.len() {
            return Ok(inst);
        }
    }
    Ok(cur)
}

pub fn normalize_dir(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"').trim_end_matches(['\\', '/']);
    if trimmed.is_empty() {
        return DEFAULT_INSTALL_DIR.to_string();
    }
    // If user picked a drive root like "D:", turn into "D:\NAPH-AIOshow"
    if trimmed.len() == 2 && trimmed.ends_with(':') {
        return format!(r"{}\NAPH-AIOshow", trimmed);
    }
    trimmed.to_string()
}

pub fn probe_service_state() -> ServiceProbe {
    let (svc_code, svc_out) =
        run_hidden("sc.exe", &["query", SERVICE_NAME]).unwrap_or((-1, String::new()));
    let service_installed = svc_code == 0;
    let service_running = service_installed && svc_out.contains("RUNNING");

    let (pawn_code, _) = run_hidden("sc.exe", &["query", "PawnIO"]).unwrap_or((-1, String::new()));
    let pawnio_installed = pawn_code == 0;

    let install_dir = detect_install_dir();
    let install_message = fs::read_to_string(install_state_path()).unwrap_or_default();

    ServiceProbe {
        service_installed,
        service_running,
        pawnio_installed,
        install_dir,
        install_message: install_message.trim().to_string(),
    }
}

pub fn launch_elevated(params_str: &str, show_window: bool) -> Result<()> {
    let exe = std::env::current_exe().context("Cannot determine current executable path")?;
    let exe_str = exe.to_string_lossy();

    let verb = wide_null("runas");
    let file = wide_null(&exe_str);
    let params = wide_null(params_str);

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

pub fn launch_install_elevated(custom_dir: Option<&str>) -> Result<()> {
    let caller_pid = std::process::id();
    let params = match custom_dir {
        Some(dir) if !dir.trim().is_empty() => {
            let clean = normalize_dir(dir).replace('"', "");
            format!("--install-elevated --caller-pid {} --dir \"{}\"", caller_pid, clean)
        }
        _ => format!("--install-elevated --caller-pid {}", caller_pid),
    };
    launch_elevated(&params, false)
}

/// Opens a native Windows folder picker dialog (topmost) and returns the selected path.
pub fn browse_folder_dialog(initial_dir: &str) -> Result<Option<String>> {
    let safe_init = initial_dir.replace('\'', "''");
    let ps = format!(
        r#"
Add-Type -AssemblyName System.Windows.Forms
[System.Windows.Forms.Application]::EnableVisualStyles()
$owner = New-Object System.Windows.Forms.Form
$owner.TopMost = $true
$dlg = New-Object System.Windows.Forms.FolderBrowserDialog
$dlg.Description = 'Chọn thư mục cài đặt NAPH-AIOshow (nên chọn ổ cứng nội bộ như C:\ hoặc D:\)'
$dlg.ShowNewFolderButton = $true
if (Test-Path '{init}') {{ $dlg.SelectedPath = '{init}' }}
$res = $dlg.ShowDialog($owner)
$owner.Dispose()
if ($res -eq [System.Windows.Forms.DialogResult]::OK -and $dlg.SelectedPath) {{
    [Console]::OutputEncoding = [System.Text.Encoding]::UTF8
    Write-Output $dlg.SelectedPath
}}
"#,
        init = safe_init
    );

    let output = Command::new("powershell.exe")
        .args(["-NoProfile", "-STA", "-Command", &ps])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .context("Không thể mở hộp thoại chọn thư mục")?;

    let selected = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if selected.is_empty() {
        Ok(None)
    } else {
        Ok(Some(selected))
    }
}

fn set_install_status(msg: &str) {
    let _ = fs::create_dir_all(data_dir());
    let _ = fs::write(install_state_path(), msg);
}

pub fn run_install_elevated(custom_dir: Option<&str>, caller_pid: Option<u32>) -> Result<()> {
    let target_dir = custom_dir
        .map(normalize_dir)
        .unwrap_or_else(detect_install_dir);

    set_install_status(&format!(
        "PROGRESS: Đang chuẩn bị cài đặt NAPH-AIOshow vào {}...",
        target_dir
    ));

    let res = do_install(&target_dir, caller_pid);
    match &res {
        Ok(()) => set_install_status(&format!(
            "OK: Cài đặt thành công tại {}! Service NAPH-AIOshow đang chạy ngầm.",
            target_dir
        )),
        Err(e) => set_install_status(&format!("ERROR: {:#}", e)),
    }
    res
}

fn do_install(install_dir: &str, caller_pid: Option<u32>) -> Result<()> {
    // Basic path validation
    let install_path = PathBuf::from(install_dir);
    if !install_path.is_absolute() {
        bail!("Đường dẫn cài đặt phải là đường dẫn tuyệt đối (ví dụ: C:\\Program Files\\NAPH-AIOshow hoặc D:\\Tools\\NAPH-AIOshow).");
    }

    let prev_dir = detect_install_dir();
    let target_exe = install_path.join(EXE_FILE_NAME);
    let target_exe_str = target_exe.to_string_lossy().to_string();

    // 1. Clean up legacy NAPHShow0c prototype service if present
    let (leg_code, _) =
        run_hidden("sc.exe", &["query", "NAPHShow0c"]).unwrap_or((-1, String::new()));
    if leg_code == 0 {
        set_install_status("PROGRESS: Đang dọn bản thử nghiệm cũ (NAPHShow0c)...");
        let _ = run_hidden("sc.exe", &["stop", "NAPHShow0c"]);
        thread::sleep(Duration::from_millis(500));
        let _ = run_hidden("sc.exe", &["delete", "NAPHShow0c"]);
        let _ = fs::remove_dir_all(r"C:\Program Files\NAPH-Show0c");
    }

    // 2. Ensure PawnIO driver is installed
    let (pawn_code, pawn_out) =
        run_hidden("sc.exe", &["query", "PawnIO"]).unwrap_or((-1, String::new()));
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
        let (recheck, _) =
            run_hidden("sc.exe", &["query", "PawnIO"]).unwrap_or((-1, String::new()));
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

    // 3. Stop running tray/widget/service & stale processes in both prev_dir and install_dir
    crate::tray::close_tray();
    crate::widget::close_widget();
    let (cur_code, _) =
        run_hidden("sc.exe", &["query", SERVICE_NAME]).unwrap_or((-1, String::new()));
    if cur_code == 0 {
        set_install_status("PROGRESS: Đang cập nhật Windows Service NAPHAIOshow...");
        let _ = run_hidden("sc.exe", &["stop", SERVICE_NAME]);
        thread::sleep(Duration::from_millis(600));
        let _ = run_hidden("sc.exe", &["delete", SERVICE_NAME]);
        thread::sleep(Duration::from_millis(600));
    }

    let my_pid = std::process::id();
    let keep_pid = caller_pid.unwrap_or(0);
    let ps_kill = format!(
        "Get-Process | Where-Object {{ $_.Id -ne {pid} -and $_.Id -ne {keep} -and ($_.Path -like '{d1}\\*' -or $_.Path -like '{d2}\\*') }} | Stop-Process -Force -ErrorAction SilentlyContinue",
        pid = my_pid,
        keep = keep_pid,
        d1 = prev_dir.replace('\'', "''"),
        d2 = install_dir.replace('\'', "''"),
    );
    let _ = run_hidden("powershell.exe", &["-NoProfile", "-Command", &ps_kill]);
    thread::sleep(Duration::from_millis(300));

    // 4. Copy binary to chosen install_dir\NAPH-AIOshow.exe
    set_install_status(&format!(
        "PROGRESS: Đang sao chép {} vào {}...",
        EXE_FILE_NAME, install_dir
    ));
    fs::create_dir_all(&install_path)
        .with_context(|| format!("Không thể tạo thư mục cài đặt {}", install_dir))?;

    let backup_exe = target_exe.with_extension("exe.old");
    let _ = fs::remove_file(&backup_exe);

    let current_exe = std::env::current_exe().context("Cannot locate current exe")?;
    if !same_path(&current_exe, &target_exe) {
        if target_exe.exists() && fs::remove_file(&target_exe).is_err() {
            // Windows allows renaming a running executable even when it cannot be deleted yet
            let _ = fs::rename(&target_exe, &backup_exe);
        }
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
                target_exe_str,
                last_err
            ));
        }
    }

    // If user moved install location to a different folder, clean up the old exe cleanly
    if !same_path(Path::new(&prev_dir), &install_path) {
        let old_exe_upper = PathBuf::from(&prev_dir).join(EXE_FILE_NAME);
        let old_exe_lower = PathBuf::from(&prev_dir).join("naph-aioshow.exe");
        if !same_path(&current_exe, &old_exe_upper) {
            let _ = fs::remove_file(&old_exe_upper);
            let _ = fs::remove_file(&old_exe_lower);
            // Remove old dir only if empty (never delete user's unrelated files!)
            let _ = fs::remove_dir(&prev_dir);
        }
    }

    // 5. Prepare shared ProgramData folder writable by standard Users (so UI needs zero UAC)
    let ddir = data_dir();
    fs::create_dir_all(&ddir)?;
    let ddir_str = ddir.to_string_lossy().to_string();
    let _ = run_hidden(
        "icacls.exe",
        &[&ddir_str, "/grant", "*S-1-5-32-545:(OI)(CI)M", "/Q"],
    );

    // 6. Register and start Windows Service (explicit --service flag)
    set_install_status("PROGRESS: Đang đăng ký & khởi chạy Windows Service...");
    let bin_path = format!("\"{}\" --service", target_exe_str);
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
        bail!(
            "sc.exe create lỗi (code {}): {}",
            create_code,
            create_out.trim()
        );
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
        bail!(
            "Không thể khởi chạy Service (code {}): {}",
            start_code,
            start_out.trim()
        );
    }

    // 7. Create Start Menu shortcut + Tray auto-start (no UAC) + Add/Remove Programs registration
    set_install_status("PROGRESS: Đang tạo lối tắt Start Menu, Icon khay & đăng ký ứng dụng...");
    let ps_exe = target_exe_str.replace('\'', "''");
    let ps_dir = install_dir.replace('\'', "''");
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
        exe = ps_exe,
        dir = ps_dir,
        ver = env!("CARGO_PKG_VERSION"),
    );
    let _ = run_hidden("powershell.exe", &["-NoProfile", "-Command", &ps_finish]);

    // Update Widget autostart path if already enabled
    if crate::widget::is_widget_autostart() {
        let _ = crate::widget::set_widget_autostart(true);
    }

    Ok(())
}

pub fn run_uninstall_elevated() -> Result<()> {
    let installed_dir = detect_install_dir();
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

    // Remove only our executable from installed_dir (and remove the dir if empty — safe if user installed into a shared folder!)
    let target_exe = PathBuf::from(&installed_dir).join(EXE_FILE_NAME);
    let current_exe = std::env::current_exe().unwrap_or_default();
    if same_path(&current_exe, &target_exe) {
        let cmd_str = format!(
            "ping 127.0.0.1 -n 3 >nul & del /f /q \"{exe}\" & rmdir \"{dir}\" 2>nul",
            exe = target_exe.to_string_lossy(),
            dir = installed_dir
        );
        let _ = Command::new("cmd.exe")
            .args(["/C", &cmd_str])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    } else {
        let _ = fs::remove_file(&target_exe);
        let _ = fs::remove_file(PathBuf::from(&installed_dir).join("naph-aioshow.exe"));
        let _ = fs::remove_dir(&installed_dir);
    }

    set_install_status("UNINSTALLED: Đã gỡ bỏ hoàn toàn Service NAPH-AIOshow.");
    Ok(())
}

fn same_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
}
