use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use windows_service::service::{
    ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus,
    ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::{define_windows_service, service_dispatcher};

use crate::config::{log_path, AppConfig, LiveStatus};
use crate::hid_display::{DisplayFrame, HidPanel};
use crate::sensors::{detect_cpu_identity, CpuTempReader, NvidiaGpuReader, SystemMetrics};

pub const SERVICE_NAME: &str = "NAPHAIOshow";

define_windows_service!(ffi_service_main, service_main);

pub fn run_as_service() -> windows_service::Result<()> {
    service_dispatcher::start(SERVICE_NAME, ffi_service_main)
}

fn service_main(_arguments: Vec<OsString>) {
    if let Err(e) = run_service_inner() {
        log_line(&format!("Service exited with error: {:#}", e));
    }
}

fn run_service_inner() -> Result<()> {
    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_for_handler = Arc::clone(&stop_flag);

    let status_handle =
        service_control_handler::register(SERVICE_NAME, move |control_event| match control_event {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                stop_for_handler.store(true, Ordering::SeqCst);
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        })?;

    status_handle.set_service_status(ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: ServiceState::Running,
        controls_accepted: ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint: Duration::default(),
        process_id: None,
    })?;

    log_line("NAPH-AIOshow service started.");
    run_monitor_loop(None, &stop_flag, false);
    log_line("NAPH-AIOshow service stopped.");

    status_handle.set_service_status(ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: ServiceState::Stopped,
        controls_accepted: ServiceControlAccept::empty(),
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint: Duration::default(),
        process_id: None,
    })?;

    Ok(())
}

pub fn run_monitor_loop(
    override_cfg: Option<AppConfig>,
    stop_flag: &AtomicBool,
    console_output: bool,
) {
    let cpu_id = detect_cpu_identity();
    let mut cfg = override_cfg.clone().unwrap_or_else(AppConfig::load);
    let mut sys_metrics = SystemMetrics::new();
    let gpu_reader = NvidiaGpuReader::try_open();

    let mut temp_reader: Option<CpuTempReader> = None;
    let mut panel: Option<HidPanel> = None;
    let mut last_err_msg = String::new();

    let mut status = LiveStatus {
        cpu_vendor: cpu_id.vendor_str.clone(),
        cpu_name: cpu_id.brand.clone(),
        gpu_name: gpu_reader
            .as_ref()
            .map(|g| g.name.clone())
            .unwrap_or_else(|| "Not detected".to_string()),
        ..Default::default()
    };

    let mut last_cfg_reload = Instant::now();
    let mut last_status_write = Instant::now() - Duration::from_secs(5);
    let mut last_sys_poll = Instant::now() - Duration::from_secs(5);
    let mut cached_cpu_load: u8 = 0;
    let mut cached_ram_load: u8 = 0;
    let mut cached_gpu_temp: Option<f32> = None;
    let mut cached_gpu_load: u8 = 0;

    while !stop_flag.load(Ordering::Relaxed) {
        // Hot-reload config.ini every 1 second when running as service
        if override_cfg.is_none() && last_cfg_reload.elapsed() >= Duration::from_secs(1) {
            cfg = AppConfig::load();
            last_cfg_reload = Instant::now();
        }

        // Poll secondary metrics (CPU %, RAM %, GPU NVML) every 1 second
        if last_sys_poll.elapsed() >= Duration::from_secs(1) {
            cached_cpu_load = sys_metrics.read_cpu_load();
            cached_ram_load = SystemMetrics::read_ram_load();
            if let Some(ref gpu) = gpu_reader {
                let (gt, gl) = gpu.read();
                cached_gpu_temp = gt;
                cached_gpu_load = gl;
            }
            status.cpu_load = cached_cpu_load;
            status.ram_load = cached_ram_load;
            status.gpu_temp_c = cached_gpu_temp;
            status.gpu_load = cached_gpu_load;
            last_sys_poll = Instant::now();
        }

        if temp_reader.is_none() {
            match CpuTempReader::open(&cpu_id) {
                Ok(r) => {
                    status.cpu_driver = r.driver_label.to_string();
                    status.pawnio_version = r.pawnio_version_str.clone();
                    status.last_error.clear();
                    if console_output {
                        println!(
                            "[OK] {} | {} ({})",
                            cpu_id.brand, r.driver_label, r.pawnio_version_str
                        );
                    } else {
                        log_line(&format!(
                            "Connected to PawnIO ({}) for {} using {}",
                            r.pawnio_version_str, cpu_id.brand, r.driver_label
                        ));
                    }
                    temp_reader = Some(r);
                    last_err_msg.clear();
                }
                Err(e) => {
                    let msg = format!("PawnIO init error: {:#}", e);
                    status.last_error = msg.clone();
                    status.write_to_disk(&cfg);
                    report_once(&msg, &mut last_err_msg, console_output);
                    sleep_interruptible(Duration::from_secs(3), stop_flag);
                    continue;
                }
            }
        }

        if panel.is_none() {
            match HidPanel::open_any() {
                Ok(p) => {
                    status.panel_name = p.model_name.to_string();
                    status.panel_pid = p.pid_string();
                    status.panel_connected = true;
                    status.last_error.clear();
                    if console_output {
                        println!("[OK] Connected to {} ({})", p.model_name, p.pid_string());
                    } else {
                        log_line(&format!(
                            "Connected to {} ({})",
                            p.model_name,
                            p.pid_string()
                        ));
                    }
                    panel = Some(p);
                    last_err_msg.clear();
                }
                Err(e) => {
                    status.panel_connected = false;
                    let msg = format!("HID init error: {:#}", e);
                    status.last_error = msg.clone();
                    status.write_to_disk(&cfg);
                    report_once(&msg, &mut last_err_msg, console_output);
                    sleep_interruptible(Duration::from_secs(3), stop_flag);
                    continue;
                }
            }
        }

        match temp_reader.as_ref().unwrap().read_temp_c() {
            Ok(cpu_temp_c) => {
                status.cpu_temp_c = Some(cpu_temp_c);
                let frame = DisplayFrame {
                    cpu_temp_c,
                    cpu_load: cached_cpu_load,
                    gpu_temp_c: cached_gpu_temp.unwrap_or(0.0),
                    gpu_load: cached_gpu_load,
                    ram_load: cached_ram_load,
                    unit: cfg.unit,
                    display_mode: cfg.display_mode,
                };
                if let Err(e) = panel.as_ref().unwrap().send_frame(&frame) {
                    status.panel_connected = false;
                    let msg = format!("HID write error (reconnecting): {:#}", e);
                    status.last_error = msg.clone();
                    report_once(&msg, &mut last_err_msg, console_output);
                    panel = None;
                } else {
                    status.last_error.clear();
                    last_err_msg.clear();
                    if console_output && last_status_write.elapsed() >= Duration::from_secs(1) {
                        let shown = cfg.unit.convert(cpu_temp_c);
                        println!(
                            "CPU: {:.1}°{} ({}%) | GPU: {}°{} ({}%) | RAM: {}%",
                            shown,
                            cfg.unit.as_str(),
                            cached_cpu_load,
                            cached_gpu_temp
                                .map(|g| format!("{:.0}", cfg.unit.convert(g)))
                                .unwrap_or_else(|| "--".to_string()),
                            cfg.unit.as_str(),
                            cached_gpu_load,
                            cached_ram_load
                        );
                    }
                }
            }
            Err(e) => {
                let msg = format!("CPU temp read error (reconnecting): {:#}", e);
                status.last_error = msg.clone();
                report_once(&msg, &mut last_err_msg, console_output);
                temp_reader = None;
            }
        }

        if last_status_write.elapsed() >= Duration::from_secs(1) {
            status.write_to_disk(&cfg);
            last_status_write = Instant::now();
        }

        sleep_interruptible(Duration::from_millis(cfg.interval_ms), stop_flag);
    }
}

fn sleep_interruptible(total: Duration, stop_flag: &AtomicBool) {
    let step = Duration::from_millis(50);
    let mut elapsed = Duration::ZERO;
    while elapsed < total && !stop_flag.load(Ordering::Relaxed) {
        let remaining = total.saturating_sub(elapsed);
        let chunk = remaining.min(step);
        std::thread::sleep(chunk);
        elapsed += chunk;
    }
}

fn report_once(msg: &str, last: &mut String, console_output: bool) {
    if last != msg {
        if console_output {
            eprintln!("[ERR] {}", msg);
        } else {
            log_line(msg);
        }
        last.clear();
        last.push_str(msg);
    }
}

fn log_line(msg: &str) {
    let path = log_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(meta) = fs::metadata(&path) {
        if meta.len() > 256 * 1024 {
            let _ = fs::remove_file(&path);
        }
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = writeln!(file, "[{}] {}", ts, msg);
    }
}
