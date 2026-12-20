mod config;
mod hid_display;
mod sensors;
mod service;
mod ui;

use std::env;
use std::sync::atomic::AtomicBool;

use anyhow::{bail, Context, Result};

use crate::config::{AppConfig, TempUnit};
use crate::hid_display::{DisplayFrame, HidPanel};
use crate::sensors::{detect_cpu_identity, CpuTempReader, NvidiaGpuReader, SystemMetrics};

fn print_usage() {
    println!(
        "NAPH-AIOshow v{} — Ultra-lightweight Jonsbo Digital Display Service",
        env!("CARGO_PKG_VERSION")
    );
    println!();
    println!("Usage:");
    println!("  naph-aioshow.exe                Run as Windows Service (or interactive console if launched directly)");
    println!("  naph-aioshow.exe --ui           Open live Control Panel UI in default browser");
    println!("  naph-aioshow.exe --console      Run live sensor -> LED loop in terminal");
    println!("  naph-aioshow.exe --probe        Inspect Jonsbo HID panel, CPU (AMD/Intel PawnIO), and NVIDIA GPU");
    println!("  naph-aioshow.exe --test <0..99> Send a fixed temperature number to the connected HID panel");
    println!("  naph-aioshow.exe --unit <C|F>   Override temperature unit in console mode");
    println!("  naph-aioshow.exe --mode <0|1>   Override OEM display mode (2009/200A) in console mode");
    println!("  naph-aioshow.exe --interval <ms> Polling interval in ms (default: 200, min: 100)");
    println!("  naph-aioshow.exe --help         Show this help");
}

fn main() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();

    if args.is_empty() {
        match service::run_as_service() {
            Ok(()) => return Ok(()),
            Err(windows_service::Error::Winapi(ref io_err))
                if io_err.raw_os_error() == Some(1063) =>
            {
                println!("Running interactively (not launched by Windows Service Manager). Press Ctrl+C to stop.");
                let stop = AtomicBool::new(false);
                service::run_monitor_loop(None, &stop, true);
                return Ok(());
            }
            Err(e) => return Err(e.into()),
        }
    }

    let mut console_mode = false;
    let mut cfg = AppConfig::load();
    let mut i = 0;

    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print_usage();
                return Ok(());
            }
            "--ui" => {
                return ui::run_ui_server(true);
            }
            "--probe" => {
                let cpu = detect_cpu_identity();
                println!("CPU Vendor   : {}", cpu.vendor_str);
                println!("CPU Brand    : {}", cpu.brand);
                println!("RAM Usage    : {}%", SystemMetrics::read_ram_load());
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
