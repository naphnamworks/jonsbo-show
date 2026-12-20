use anyhow::{anyhow, Context, Result};
use hidapi::{HidApi, HidDevice};
use windows_sys::Win32::Foundation::SYSTEMTIME;
use windows_sys::Win32::System::SystemInformation::GetLocalTime;

use crate::config::TempUnit;

pub const JONSBO_VID: u16 = 0x5131;

/// Known USB HID PIDs supported by JONSBO PC Monitor (from reverse-engineered protocol):
///   0x2007: Jonsbo Reference (TH-240, TH-360, CR-series digital coolers...)
///   0x2009: Ocypus Digital Series
///   0x200A: Ruituo Digital Series
pub const KNOWN_PIDS: &[(u16, &str)] = &[
    (0x2007, "Jonsbo Digital Display"),
    (0x2009, "Ocypus Digital Display"),
    (0x200A, "Ruituo Digital Display"),
];

#[derive(Debug, Clone, Copy, Default)]
pub struct DisplayFrame {
    pub cpu_temp_c: f32,
    pub cpu_load: u8,
    pub gpu_temp_c: f32,
    pub gpu_load: u8,
    pub ram_load: u8,
    pub unit: TempUnit,
    pub display_mode: u8,
}

impl Default for TempUnit {
    fn default() -> Self {
        TempUnit::Celsius
    }
}

pub struct HidPanel {
    device: HidDevice,
    pub pid: u16,
    pub model_name: &'static str,
}

impl HidPanel {
    pub fn open_any() -> Result<Self> {
        let api = HidApi::new().context("Failed to initialize HID API")?;

        for &(pid, name) in KNOWN_PIDS {
            if let Ok(device) = api.open(JONSBO_VID, pid) {
                return Ok(Self {
                    device,
                    pid,
                    model_name: name,
                });
            }
        }

        Err(anyhow!(
            "No supported Jonsbo/Ocypus/Ruituo HID display found (VID {:04X}, PIDs 2007/2009/200A)",
            JONSBO_VID
        ))
    }

    pub fn pid_string(&self) -> String {
        format!("{:04X}:{:04X}", JONSBO_VID, self.pid)
    }

    /// Packs and writes the 65-byte Windows HID output report (0x00 report-ID prefix + 64-byte payload).
    ///
    /// Wire payload layout (verified against JONSBO PC Monitor & live TH-240 hardware):
    ///   p[0..3]  = [0x00, 0x01, 0x02] constant header
    ///   p[3..5]  = CPU temp (integer, hundredths) in selected unit
    ///   p[5]     = temp unit (0 = Celsius, 1 = Fahrenheit)
    ///   p[6]     = CPU utilization %
    ///   p[13..15]= GPU temp (integer, hundredths) in selected unit
    ///   p[15]    = temp unit
    ///   p[16]    = GPU utilization %
    ///   p[25..33]= local clock/calendar (year/1000, year%100, month, day, hour, min, sec, weekday)
    ///   p[33]    = RAM utilization %
    ///   p[40..42]= display mode (0 or 1, used by OEM 2009/200A firmware)
    pub fn send_frame(&self, f: &DisplayFrame) -> Result<()> {
        let mut buf = [0u8; 65];
        buf[0] = 0x00; // Windows Report-ID prefix (stripped by HIDCLASS before wire)

        let p = &mut buf[1..65];
        p[0] = 0x00;
        p[1] = 0x01;
        p[2] = 0x02;

        let (cpu_whole, cpu_frac) = encode_fixed2(f.unit.convert(f.cpu_temp_c));
        let unit_byte = f.unit.wire_byte();

        p[3] = cpu_whole;
        p[4] = cpu_frac;
        p[5] = unit_byte;
        p[6] = f.cpu_load.min(100);

        let (gpu_whole, gpu_frac) = encode_fixed2(f.unit.convert(f.gpu_temp_c));
        p[13] = gpu_whole;
        p[14] = gpu_frac;
        p[15] = unit_byte;
        p[16] = f.gpu_load.min(100);

        // Local date & time via Win32 GetLocalTime
        let mut st: SYSTEMTIME = unsafe { std::mem::zeroed() };
        unsafe { GetLocalTime(&mut st) };
        p[25] = (st.wYear / 1000) as u8;
        p[26] = (st.wYear % 100) as u8;
        p[27] = st.wMonth as u8;
        p[28] = st.wDay as u8;
        p[29] = st.wHour as u8;
        p[30] = st.wMinute as u8;
        p[31] = st.wSecond as u8;
        p[32] = st.wDayOfWeek as u8;

        p[33] = f.ram_load.min(100);
        p[40] = f.display_mode.min(1);
        p[41] = f.display_mode.min(1);

        let written = self
            .device
            .write(&buf)
            .context("Failed to write HID report to Jonsbo display")?;
        if written == 0 {
            return Err(anyhow!("HID write returned 0 bytes"));
        }
        Ok(())
    }
}

fn encode_fixed2(val: f32) -> (u8, u8) {
    if !val.is_finite() || val <= 0.0 {
        return (0, 0);
    }
    let clamped = val.clamp(0.0, 255.0);
    let whole = clamped.floor() as u8;
    let frac = ((clamped - f32::from(whole)) * 100.0)
        .floor()
        .clamp(0.0, 99.0) as u8;
    (whole, frac)
}

pub fn probe_hid() -> Result<()> {
    let api = HidApi::new().context("Failed to initialize HID API")?;
    let mut found = false;

    for info in api.device_list() {
        if info.vendor_id() == JONSBO_VID {
            if let Some(&(_, label)) = KNOWN_PIDS.iter().find(|&&(pid, _)| pid == info.product_id())
            {
                found = true;
                println!("Found {}: {:04X}:{:04X}", label, info.vendor_id(), info.product_id());
                println!("  Path         : {}", info.path().to_string_lossy());
                println!("  Product      : {:?}", info.product_string());
                println!("  UsagePage    : 0x{:04X} | Usage: 0x{:04X}", info.usage_page(), info.usage());

                if let Ok(dev) = info.open_device(&api) {
                    let mut desc = [0u8; 4096];
                    if let Ok(len) = dev.get_report_descriptor(&mut desc) {
                        let hex: Vec<String> =
                            desc[..len].iter().map(|b| format!("{:02X}", b)).collect();
                        println!("  ReportDesc({}B): {}", len, hex.join(" "));
                    }
                }
            }
        }
    }

    if !found {
        println!(
            "No supported HID display matching VID {:04X} (PIDs 2007/2009/200A) found.",
            JONSBO_VID
        );
    }

    Ok(())
}
