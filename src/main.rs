#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod hid_display;
mod installer;
mod sensors;
mod service;
mod tray;
mod ui;
mod widget;

use std::env;
use std::sync::atomic::AtomicBool;

use anyhow::{bail, Context, Result};
use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};

use crate::config::{AppConfig, TempUnit};
use crate::hid_display::{DisplayFrame, HidPanel};
use crate::sensors::{detect_cpu_identity, CpuTempReader, NvidiaGpuReader, SystemMetrics};

fn attach_parent_console() {
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn extract_flag_arg(args: &[String], flag: &str) -> Option<String> {
    for i in 0..args.len() {
        if args[i] == flag {
            if let Some(val) = args.get(i + 1) {
                return Some(val.clone());
            }
        }
    }
    None
}

fn print_usage() {
    println!(
        "NAPH-AIOshow v{} — Single-file Jonsbo Digital Display Service & Control Panel",
        env!("CARGO_PKG_VERSION")
    );
    println!();
    println!("Usage:");
    println!("  NAPH-AIOshow.exe                Double-click to open the Control Panel UI");
    println!("  NAPH-AIOshow.exe --tray         Run the Windows System Tray icon");
    println!("  NAPH-AIOshow.exe --widget       Open the floating Desktop Widget");
    println!("  NAPH-AIOshow.exe --service      Run as Windows Service (invoked by Windows SCM)");
    println!("  NAPH-AIOshow.exe --install [--dir <path>]  Install PawnIO + Windows Service (prompts UAC)");
    println!("  NAPH-AIOshow.exe --uninstall               Uninstall Windows Service & files (prompts UAC)");
    println!("  NAPH-AIOshow.exe --console      Run live sensor -> LED loop in terminal");
    println!("  NAPH-AIOshow.exe --probe        Inspect Jonsbo HID panel, CPU (AMD/Intel), and GPU");
    println!("  NAPH-AIOshow.exe --test <0..99> Send a fixed temperature number to the LED display");
}

fn main() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();

    // Double-click (no arguments): ensure tray icon is running if installed, and open native desktop window
    if args.is_empty() {
        if installer::probe_service_state().service_installed {
            let _ = tray::launch_tray();
        }
        return ui::run_ui_window();
    }

    match args[0].as_str() {
        "--service" => {
            service::run_as_service()?;
            return Ok(());
        }
        "--ui" => {
            return ui::run_ui_window();
        }
        "--tray" => {
            return tray::run_tray();
        }
        "--widget" => {
            return widget::run_widget();
        }
        "--install" => {
            let custom_dir = extract_flag_arg(&args, "--dir");
            return installer::launch_install_elevated(custom_dir.as_deref());
        }
        "--install-elevated" => {
            let custom_dir = extract_flag_arg(&args, "--dir");
            let caller_pid = extract_flag_arg(&args, "--caller-pid").and_then(|s| s.parse().ok());
            return installer::run_install_elevated(custom_dir.as_deref(), caller_pid);
        }
        "--uninstall" => {
            return installer::launch_elevated("--uninstall-elevated", false);
        }
        "--uninstall-elevated" => {
            return installer::run_uninstall_elevated();
        }
        _ => {}
    }

    // CLI / developer subcommands: attach to parent terminal if invoked from PowerShell/cmd
    attach_parent_console();

    let mut console_mode = false;
    let mut cfg = AppConfig::load();
    let mut i = 0;

    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print_usage();
                return Ok(());
            }
            "--probe" => {
                let cpu = detect_cpu_identity();
                let svc = installer::probe_service_state();
                println!("CPU Vendor   : {}", cpu.vendor_str);
                println!("CPU Brand    : {}", cpu.brand);
                println!("RAM Usage    : {}%", SystemMetrics::read_ram_load());
                println!(
                    "Service      : installed={} running={} pawnio={}",
                    svc.service_installed, svc.service_running, svc.pawnio_installed
                );
                println!();

                hid_display::probe_hid()?;
                println!();

                match CpuTempReader::open(&cpu) {
                    Ok(reader) => {
                        println!(
                            "PawnIO       : {} ({})",
                            reader.pawnio_version_str, reader.driver_label
                        );
                        match reader.read_temp_c() {
                            Ok(t) => println!("CPU Temp     : {:.1} °C", t),
                            Err(e) => println!("CPU Temp     : ERROR ({:#})", e),
                        }
                    }
                    Err(e) => println!("PawnIO       : NOT READY ({:#})", e),
                }

                if let Some(gpu) = NvidiaGpuReader::try_open() {
                    let (gt, gl) = gpu.read();
                    println!(
                        "NVIDIA GPU   : {} | Temp: {} | Load: {}%",
                        gpu.name,
                        gt.map(|v| format!("{:.0} °C", v))
                            .unwrap_or_else(|| "--".to_string()),
                        gl
                    );
                } else {
                    println!("NVIDIA GPU   : Not detected (optional)");
                }
                return Ok(());
            }
            "--test" => {
                let val_str = args
                    .get(i + 1)
                    .context("Missing temperature value after --test (expected 0..99)")?;
                let temp: f32 = val_str
                    .parse()
                    .context("Invalid temperature value (expected number 0..99)")?;
                let panel = HidPanel::open_any()?;
                panel.send_frame(&DisplayFrame {
                    cpu_temp_c: temp,
                    unit: cfg.unit,
                    display_mode: cfg.display_mode,
                    ..Default::default()
                })?;
                println!(
                    "Sent {:.1}°{} to {} ({})!",
                    cfg.unit.convert(temp),
                    cfg.unit.as_str(),
                    panel.model_name,
                    panel.pid_string()
                );
                return Ok(());
            }
            "-c" | "--console" => {
                console_mode = true;
            }
            "--unit" => {
                let val = args.get(i + 1).context("Missing value after --unit (C or F)")?;
                cfg.unit = if val.eq_ignore_ascii_case("F") {
                    TempUnit::Fahrenheit
                } else {
                    TempUnit::Celsius
                };
                i += 1;
            }
            "--mode" => {
                let val = args.get(i + 1).context("Missing value after --mode (0 or 1)")?;
                cfg.display_mode = val.parse::<u8>().context("Invalid --mode")?.min(1);
                i += 1;
            }
            "--interval" => {
                let val = args
                    .get(i + 1)
                    .context("Missing milliseconds value after --interval")?;
                cfg.interval_ms = val.parse::<u64>().context("Invalid --interval")?.clamp(100, 1000);
                i += 1;
            }
            other => {
                bail!("Unknown argument: {} (use --help)", other);
            }
        }
        i += 1;
    }

    if console_mode {
        let stop = AtomicBool::new(false);
        service::run_monitor_loop(Some(cfg), &stop, true);
    } else {
        print_usage();
    }

    Ok(())
}
