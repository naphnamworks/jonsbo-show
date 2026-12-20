use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TempUnit {
    #[default]
    Celsius,
    Fahrenheit,
}

impl TempUnit {
    pub fn as_str(self) -> &'static str {
        match self {
            TempUnit::Celsius => "C",
            TempUnit::Fahrenheit => "F",
        }
    }

    pub fn wire_byte(self) -> u8 {
        match self {
            TempUnit::Celsius => 0,
            TempUnit::Fahrenheit => 1,
        }
    }

    pub fn convert(self, celsius: f32) -> f32 {
        match self {
            TempUnit::Celsius => celsius,
            TempUnit::Fahrenheit => celsius * 9.0 / 5.0 + 32.0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub unit: TempUnit,
    pub display_mode: u8,
    pub interval_ms: u64,
    pub widget_x: i32,
    pub widget_y: i32,
    pub widget_topmost: bool,
    pub widget_compact: bool,
    pub widget_opacity: u8, // 140..=255
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            unit: TempUnit::Celsius,
            display_mode: 0,
            interval_ms: 200,
            widget_x: 32,
            widget_y: 32,
            widget_topmost: true,
            widget_compact: false,
            widget_opacity: 235,
        }
    }
}

pub fn data_dir() -> PathBuf {
    let base = std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".to_string());
    PathBuf::from(base).join("NAPH-AIOshow")
}

pub fn config_path() -> PathBuf {
    data_dir().join("config.ini")
}

pub fn status_path() -> PathBuf {
    data_dir().join("status.json")
}

pub fn log_path() -> PathBuf {
    data_dir().join("service.log")
}

pub fn install_state_path() -> PathBuf {
    data_dir().join("install_state.txt")
}

impl AppConfig {
    pub fn load() -> Self {
        let mut cfg = Self::default();
        let Ok(text) = fs::read_to_string(config_path()) else {
            return cfg;
        };
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                let k = k.trim();
                let v = v.trim();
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
                    "widget_x" => {
                        if let Ok(x) = v.parse::<i32>() {
                            cfg.widget_x = x;
                        }
                    }
                    "widget_y" => {
                        if let Ok(y) = v.parse::<i32>() {
                            cfg.widget_y = y;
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
        cfg
    }

    pub fn save(&self) -> Result<()> {
        let dir = data_dir();
        fs::create_dir_all(&dir)?;
        let content = format!(
            concat!(
                "# NAPH-AIOshow configuration (auto-reloaded)\r\n",
                "unit={}\r\n",
                "display_mode={}\r\n",
                "interval_ms={}\r\n",
                "widget_x={}\r\n",
                "widget_y={}\r\n",
                "widget_topmost={}\r\n",
                "widget_compact={}\r\n",
                "widget_opacity={}\r\n",
            ),
            self.unit.as_str(),
            self.display_mode.min(1),
            self.interval_ms.clamp(100, 1000),
            self.widget_x,
            self.widget_y,
            if self.widget_topmost { 1 } else { 0 },
            if self.widget_compact { 1 } else { 0 },
            self.widget_opacity.clamp(140, 255),
        );
        fs::write(config_path(), content)?;
        Ok(())
    }
}

#[derive(Debug, Clone, Default)]
pub struct LiveStatus {
    pub cpu_vendor: String,
    pub cpu_name: String,
    pub cpu_driver: String,
    pub pawnio_version: String,
    pub panel_name: String,
    pub panel_pid: String,
    pub panel_connected: bool,
    pub cpu_temp_c: Option<f32>,
    pub cpu_load: u8,
    pub gpu_name: String,
    pub gpu_temp_c: Option<f32>,
    pub gpu_load: u8,
    pub ram_load: u8,
    pub last_error: String,
}

pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out
}

impl LiveStatus {
    pub fn write_to_disk(&self, cfg: &AppConfig) {
        let dir = data_dir();
        let _ = fs::create_dir_all(&dir);
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        let cpu_temp_json = match self.cpu_temp_c {
            Some(t) => format!("{:.1}", t),
            None => "null".to_string(),
        };
        let gpu_temp_json = match self.gpu_temp_c {
            Some(t) => format!("{:.1}", t),
            None => "null".to_string(),
        };

        let json = format!(
            concat!(
                "{{\n",
                "  \"version\": \"{}\",\n",
                "  \"updated_unix\": {},\n",
                "  \"cpu_vendor\": \"{}\",\n",
                "  \"cpu_name\": \"{}\",\n",
                "  \"cpu_driver\": \"{}\",\n",
                "  \"pawnio_version\": \"{}\",\n",
                "  \"panel_name\": \"{}\",\n",
                "  \"panel_pid\": \"{}\",\n",
                "  \"panel_connected\": {},\n",
                "  \"cpu_temp_c\": {},\n",
                "  \"cpu_load\": {},\n",
                "  \"gpu_name\": \"{}\",\n",
                "  \"gpu_temp_c\": {},\n",
                "  \"gpu_load\": {},\n",
                "  \"ram_load\": {},\n",
                "  \"unit\": \"{}\",\n",
                "  \"display_mode\": {},\n",
                "  \"interval_ms\": {},\n",
                "  \"last_error\": \"{}\"\n",
                "}}\n"
            ),
            env!("CARGO_PKG_VERSION"),
            ts,
            json_escape(&self.cpu_vendor),
            json_escape(&self.cpu_name),
            json_escape(&self.cpu_driver),
            json_escape(&self.pawnio_version),
            json_escape(&self.panel_name),
            json_escape(&self.panel_pid),
            self.panel_connected,
            cpu_temp_json,
            self.cpu_load,
            json_escape(&self.gpu_name),
            gpu_temp_json,
            self.gpu_load,
            self.ram_load,
            cfg.unit.as_str(),
            cfg.display_mode,
            cfg.interval_ms,
            json_escape(&self.last_error),
        );

        let tmp = status_path().with_extension("json.tmp");
        if fs::write(&tmp, &json).is_ok() {
            if fs::rename(&tmp, status_path()).is_err() {
                let _ = fs::write(status_path(), &json);
                let _ = fs::remove_file(&tmp);
            }
        }
    }
}
