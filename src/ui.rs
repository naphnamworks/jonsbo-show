use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};

use crate::config::{status_path, AppConfig, TempUnit};
use crate::hid_display::{DisplayFrame, HidPanel};

static UI_HTML: &str = include_str!("ui.html");

pub fn run_ui_server(open_browser: bool) -> Result<()> {
    let listener =
        TcpListener::bind("127.0.0.1:0").context("Failed to bind local UI HTTP server")?;
    let port = listener.local_addr()?.port();
    let url = format!("http://127.0.0.1:{}/", port);

    println!("NAPH-AIOshow Control Panel running at {}", url);
    println!("Press Ctrl+C or click 'Đóng UI' in the page to exit (background service stays running).");

    if open_browser {
        let _ = Command::new("cmd")
            .args(["/C", "start", "", &url])
            .spawn();
    }

    listener.set_nonblocking(true)?;
    let stop = Arc::new(AtomicBool::new(false));

    while !stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _)) => {
                let _ = handle_client(stream, &stop);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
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
        ("GET", "/api/status") => {
            let json = fs::read_to_string(status_path()).unwrap_or_else(|_| {
                let cfg = AppConfig::load();
                format!(
                    r#"{{"version":"{}","updated_unix":0,"unit":"{}","display_mode":{},"interval_ms":{},"panel_connected":false,"last_error":"Service not running"}}"#,
                    env!("CARGO_PKG_VERSION"),
                    cfg.unit.as_str(),
                    cfg.display_mode,
                    cfg.interval_ms
                )
            });
            respond(&mut stream, "200 OK", "application/json; charset=utf-8", &json)?;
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
                    &format!("Failed to save config.ini: {}", e),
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

fn respond(stream: &mut TcpStream, status: &str, content_type: &str, body: &str) -> Result<()> {
    let header = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        status,
        content_type,
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(body.as_bytes())?;
    stream.flush()?;
    Ok(())
}
