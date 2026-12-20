use std::arch::x86_64::__cpuid;
use std::ffi::{c_char, c_int, c_uint, c_void, CStr};
use std::ptr;

use anyhow::{anyhow, bail, Context, Result};
use windows_sys::Win32::Foundation::{
    CloseHandle, FILETIME, FreeLibrary, GetLastError, HANDLE, HMODULE, INVALID_HANDLE_VALUE,
    WAIT_ABANDONED, WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, GetSystemTimes, ReleaseMutex, WaitForSingleObject,
};

/// Official signed PawnIO modules (from namazso/PawnIO.Modules v0.2.12, LGPL-2.1).
static AMD_FAMILY17_BIN: &[u8] = include_bytes!("../assets/AMDFamily17.bin");
static INTEL_MSR_BIN: &[u8] = include_bytes!("../assets/IntelMSR.bin");

// PawnIO IOCTLs (namazso/PawnIO pawnio_um.h)
const PAWNIO_DEVICE_TYPE: u32 = 41394;
const fn ctl_code(device_type: u32, function: u32) -> u32 {
    (device_type << 16) | (function << 2)
}
const IOCTL_PIO_LOAD_BINARY: u32 = ctl_code(PAWNIO_DEVICE_TYPE, 0x821);
const IOCTL_PIO_EXECUTE_FN: u32 = ctl_code(PAWNIO_DEVICE_TYPE, 0x841);
const IOCTL_PIO_VERSION: u32 = ctl_code(PAWNIO_DEVICE_TYPE, 0x861);
const FN_NAME_LENGTH: usize = 32;
const GENERIC_READ_WRITE: u32 = 0x8000_0000 | 0x4000_0000;

// AMD Zen SMN thermal register
const SMN_THM_TCON_CUR_TMP: u64 = 0x0005_9800;
const CUR_TEMP_RANGE_SEL_BIT: u32 = 0x0008_0000;
const CUR_TEMP_TJ_SEL_MASK: u32 = 0x0003_0000;

// Intel thermal MSRs
const MSR_IA32_TEMPERATURE_TARGET: u64 = 0x0000_01A2;
const MSR_IA32_PACKAGE_THERM_STATUS: u64 = 0x0000_01B1;
const MSR_IA32_THERM_STATUS: u64 = 0x0000_019C;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CpuVendor {
    Amd,
    Intel,
    Unknown,
}

#[derive(Debug, Clone)]
pub struct CpuIdentity {
    pub vendor: CpuVendor,
    pub vendor_str: String,
    pub brand: String,
}

#[allow(unused_unsafe)]
pub fn detect_cpu_identity() -> CpuIdentity {
    let leaf0 = unsafe { __cpuid(0) };
    let mut vendor_bytes = [0u8; 12];
    vendor_bytes[0..4].copy_from_slice(&leaf0.ebx.to_le_bytes());
    vendor_bytes[4..8].copy_from_slice(&leaf0.edx.to_le_bytes());
    vendor_bytes[8..12].copy_from_slice(&leaf0.ecx.to_le_bytes());
    let vendor_str = String::from_utf8_lossy(&vendor_bytes).trim().to_string();

    let vendor = match vendor_str.as_str() {
        "AuthenticAMD" => CpuVendor::Amd,
        "GenuineIntel" => CpuVendor::Intel,
        _ => CpuVendor::Unknown,
    };

    let ext_max = unsafe { __cpuid(0x8000_0000) }.eax;
    let brand = if ext_max >= 0x8000_0004 {
        let mut bytes = [0u8; 48];
        for (idx, leaf) in [0x8000_0002u32, 0x8000_0003, 0x8000_0004]
            .iter()
            .enumerate()
        {
            let res = unsafe { __cpuid(*leaf) };
            let off = idx * 16;
            bytes[off..off + 4].copy_from_slice(&res.eax.to_le_bytes());
            bytes[off + 4..off + 8].copy_from_slice(&res.ebx.to_le_bytes());
            bytes[off + 8..off + 12].copy_from_slice(&res.ecx.to_le_bytes());
            bytes[off + 12..off + 16].copy_from_slice(&res.edx.to_le_bytes());
        }
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        String::from_utf8_lossy(&bytes[..end])
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    } else {
        vendor_str.clone()
    };

    CpuIdentity {
        vendor,
        vendor_str,
        brand,
    }
}

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

struct PciMutexGuard {
    handle: HANDLE,
    locked: bool,
}

impl PciMutexGuard {
    fn acquire(handle: HANDLE) -> Self {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return Self {
                handle: ptr::null_mut(),
                locked: false,
            };
        }
        let wait = unsafe { WaitForSingleObject(handle, 1000) };
        let locked = wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED;
        Self { handle, locked }
    }
}

impl Drop for PciMutexGuard {
    fn drop(&mut self) {
        if self.locked && !self.handle.is_null() {
            unsafe {
                ReleaseMutex(self.handle);
            }
        }
    }
}

enum CpuBackend {
    AmdSmn {
        pci_mutex: HANDLE,
        legacy_offset_c: f32,
    },
    IntelMsr {
        tj_max_c: f32,
    },
}

pub struct CpuTempReader {
    handle: HANDLE,
    backend: CpuBackend,
    pub driver_label: &'static str,
    pub pawnio_version_str: String,
}

impl CpuTempReader {
    pub fn open(cpu: &CpuIdentity) -> Result<Self> {
        let handle = open_pawnio_device().context(
            "Failed to open PawnIO driver. Install PawnIO (winget install namazso.PawnIO) and run as Windows Service / Administrator",
        )?;

        let pawnio_version_str = query_pawnio_version(handle)
            .map(|(a, b, c)| format!("v{}.{}.{}", a, b, c))
            .unwrap_or_else(|_| "installed".to_string());

        match cpu.vendor {
            CpuVendor::Amd => {
                if let Err(e) = load_pawnio_module(handle, AMD_FAMILY17_BIN) {
                    unsafe { CloseHandle(handle) };
                    return Err(e).context("Failed to load AMDFamily17.bin into PawnIO");
                }
                let legacy_offset_c = amd_legacy_tctl_offset(&cpu.brand);
                Ok(Self {
                    handle,
                    backend: CpuBackend::AmdSmn {
                        pci_mutex: create_pci_mutex(),
                        legacy_offset_c,
                    },
                    driver_label: "PawnIO · AMDFamily17 (SMN)",
                    pawnio_version_str,
                })
            }
            CpuVendor::Intel => {
                if let Err(e) = load_pawnio_module(handle, INTEL_MSR_BIN) {
                    unsafe { CloseHandle(handle) };
                    return Err(e).context("Failed to load IntelMSR.bin into PawnIO");
                }
                let tj_max_c = read_intel_tj_max(handle).unwrap_or(100.0);
                Ok(Self {
                    handle,
                    backend: CpuBackend::IntelMsr { tj_max_c },
                    driver_label: "PawnIO · IntelMSR (0x1A2/0x1B1)",
                    pawnio_version_str,
                })
            }
            CpuVendor::Unknown => {
                unsafe { CloseHandle(handle) };
                bail!("Unsupported CPU vendor: {}", cpu.vendor_str);
            }
        }
    }

    pub fn read_temp_c(&self) -> Result<f32> {
        match &self.backend {
            CpuBackend::AmdSmn {
                pci_mutex,
                legacy_offset_c,
            } => {
                let _guard = PciMutexGuard::acquire(*pci_mutex);
                let mut out = [0u64; 1];
                let n = execute_pawnio(
                    self.handle,
                    "ioctl_read_smn",
                    &[SMN_THM_TCON_CUR_TMP],
                    &mut out,
                )?;
                if n < 1 {
                    bail!("ioctl_read_smn returned no data");
                }
                let raw = out[0] as u32;
                if raw == 0 || raw == 0xFFFF_FFFF {
                    bail!("Invalid AMD SMN register value: 0x{:08X}", raw);
                }
                let mut temp_c = ((raw >> 21) & 0x7FF) as f32 * 0.125;
                let has_range_offset = (raw & CUR_TEMP_RANGE_SEL_BIT) != 0
                    || (raw & CUR_TEMP_TJ_SEL_MASK) == CUR_TEMP_TJ_SEL_MASK;
                if has_range_offset {
                    temp_c -= 49.0;
                }
                temp_c += *legacy_offset_c;
                if !(-20.0..=130.0).contains(&temp_c) {
                    bail!(
                        "Out-of-range AMD temperature: {:.1}°C (raw=0x{:08X})",
                        temp_c,
                        raw
                    );
                }
                Ok(temp_c)
            }
            CpuBackend::IntelMsr { tj_max_c } => {
                // Prefer package thermal status (0x1B1); fall back to core thermal status (0x19C).
                let mut out = [0u64; 1];
                if execute_pawnio(
                    self.handle,
                    "ioctl_read_msr",
                    &[MSR_IA32_PACKAGE_THERM_STATUS],
                    &mut out,
                )
                .is_ok()
                {
                    let val = out[0];
                    let delta = ((val >> 16) & 0x7F) as f32;
                    let temp = tj_max_c - delta;
                    if (0.0..=130.0).contains(&temp) && val != 0 {
                        return Ok(temp);
                    }
                }

                execute_pawnio(
                    self.handle,
                    "ioctl_read_msr",
                    &[MSR_IA32_THERM_STATUS],
                    &mut out,
                )?;
                let val = out[0];
                if (val & (1 << 31)) == 0 {
                    bail!("Intel IA32_THERM_STATUS reading-valid bit is 0");
                }
                let delta = ((val >> 16) & 0x7F) as f32;
                let temp = tj_max_c - delta;
                if !(0.0..=130.0).contains(&temp) {
                    bail!("Out-of-range Intel temperature: {:.1}°C", temp);
                }
                Ok(temp)
            }
        }
    }
}

impl Drop for CpuTempReader {
    fn drop(&mut self) {
        unsafe {
            if !self.handle.is_null() && self.handle != INVALID_HANDLE_VALUE {
                CloseHandle(self.handle);
            }
            if let CpuBackend::AmdSmn { pci_mutex, .. } = self.backend {
                if !pci_mutex.is_null() && pci_mutex != INVALID_HANDLE_VALUE {
                    CloseHandle(pci_mutex);
                }
            }
        }
    }
}

fn amd_legacy_tctl_offset(brand: &str) -> f32 {
    if brand.contains("1600X") || brand.contains("1700X") || brand.contains("1800X") {
        -20.0
    } else if brand.contains("2700X") {
        -10.0
    } else if brand.contains("Threadripper 19") || brand.contains("Threadripper 29") {
        -27.0
    } else {
        0.0
    }
}

fn read_intel_tj_max(handle: HANDLE) -> Result<f32> {
    let mut out = [0u64; 1];
    execute_pawnio(
        handle,
        "ioctl_read_msr",
        &[MSR_IA32_TEMPERATURE_TARGET],
        &mut out,
    )?;
    let tj = ((out[0] >> 16) & 0xFF) as f32;
    if (60.0..=125.0).contains(&tj) {
        Ok(tj)
    } else {
        Ok(100.0)
    }
}

fn open_pawnio_device() -> Result<HANDLE> {
    let candidates = [r"\\?\GLOBALROOT\Device\PawnIO", r"\\.\PawnIO"];
    let mut last_err = 0u32;

    for path in candidates {
        let wpath = wide_null(path);
        let handle = unsafe {
            CreateFileW(
                wpath.as_ptr(),
                GENERIC_READ_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                ptr::null(),
                OPEN_EXISTING,
                0,
                ptr::null_mut(),
            )
        };
        if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
            return Ok(handle);
        }
        last_err = unsafe { GetLastError() };
    }

    Err(anyhow!(
        "Could not open PawnIO device (last Win32 error {})",
        last_err
    ))
}

fn query_pawnio_version(handle: HANDLE) -> Result<(u32, u32, u32)> {
    let mut version: u32 = 0;
    let mut returned: u32 = 0;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_PIO_VERSION,
            ptr::null(),
            0,
            (&mut version as *mut u32).cast::<c_void>(),
            std::mem::size_of::<u32>() as u32,
            &mut returned,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        bail!("IOCTL_PIO_VERSION failed (Win32 error {})", unsafe {
            GetLastError()
        });
    }
    Ok(((version >> 16) & 0xFF, (version >> 8) & 0xFF, version & 0xFF))
}

fn load_pawnio_module(handle: HANDLE, blob: &[u8]) -> Result<()> {
    let mut returned: u32 = 0;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_PIO_LOAD_BINARY,
            blob.as_ptr().cast::<c_void>(),
            blob.len() as u32,
            ptr::null_mut(),
            0,
            &mut returned,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        bail!("IOCTL_PIO_LOAD_BINARY failed (Win32 error {})", unsafe {
            GetLastError()
        });
    }
    Ok(())
}

fn execute_pawnio(
    handle: HANDLE,
    fn_name: &str,
    inputs: &[u64],
    outputs: &mut [u64],
) -> Result<usize> {
    let name_bytes = fn_name.as_bytes();
    if name_bytes.len() >= FN_NAME_LENGTH {
        bail!("PawnIO function name too long: {}", fn_name);
    }

    let in_byte_len = FN_NAME_LENGTH + inputs.len() * std::mem::size_of::<u64>();
    let mut in_buf = vec![0u8; in_byte_len];
    in_buf[..name_bytes.len()].copy_from_slice(name_bytes);
    for (i, &val) in inputs.iter().enumerate() {
        let start = FN_NAME_LENGTH + i * 8;
        in_buf[start..start + 8].copy_from_slice(&val.to_le_bytes());
    }

    let out_byte_len = outputs.len() * std::mem::size_of::<u64>();
    let mut returned: u32 = 0;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_PIO_EXECUTE_FN,
            in_buf.as_ptr().cast::<c_void>(),
            in_buf.len() as u32,
            outputs.as_mut_ptr().cast::<c_void>(),
            out_byte_len as u32,
            &mut returned,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        bail!(
            "IOCTL_PIO_EXECUTE_FN('{}') failed (Win32 error {})",
            fn_name,
            unsafe { GetLastError() }
        );
    }

    Ok((returned as usize) / std::mem::size_of::<u64>())
}

fn create_pci_mutex() -> HANDLE {
    let name = wide_null(r"Global\Access_PCI");
    let handle = unsafe { CreateMutexW(ptr::null(), 0, name.as_ptr()) };
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        ptr::null_mut()
    } else {
        handle
    }
}

// ---------- Win32 System Load (CPU % & RAM %) ----------

pub struct SystemMetrics {
    prev_idle: u64,
    prev_kernel: u64,
    prev_user: u64,
    initialized: bool,
    last_cpu_load: u8,
}

impl SystemMetrics {
    pub fn new() -> Self {
        let mut s = Self {
            prev_idle: 0,
            prev_kernel: 0,
            prev_user: 0,
            initialized: false,
            last_cpu_load: 0,
        };
        let _ = s.read_cpu_load();
        s
    }

    pub fn read_cpu_load(&mut self) -> u8 {
        let mut idle = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut kernel = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut user = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let ok = unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) };
        if ok == 0 {
            return self.last_cpu_load;
        }
        let idle_u = ft_to_u64(idle);
        let kernel_u = ft_to_u64(kernel);
        let user_u = ft_to_u64(user);

        if !self.initialized {
            self.prev_idle = idle_u;
            self.prev_kernel = kernel_u;
            self.prev_user = user_u;
            self.initialized = true;
            return 0;
        }

        let d_idle = idle_u.saturating_sub(self.prev_idle);
        let d_kernel = kernel_u.saturating_sub(self.prev_kernel);
        let d_user = user_u.saturating_sub(self.prev_user);
        let total = d_kernel.saturating_add(d_user);

        if total > 0 {
            let busy = total.saturating_sub(d_idle);
            let pct = ((busy as f64 / total as f64) * 100.0).round().clamp(0.0, 100.0) as u8;
            self.last_cpu_load = pct;
            self.prev_idle = idle_u;
            self.prev_kernel = kernel_u;
            self.prev_user = user_u;
        }

        self.last_cpu_load
    }

    pub fn read_ram_load() -> u8 {
        let mut mem: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        mem.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        if unsafe { GlobalMemoryStatusEx(&mut mem) } != 0 {
            mem.dwMemoryLoad.min(100) as u8
        } else {
            0
        }
    }
}

fn ft_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

// ---------- Dynamic NVIDIA NVML GPU Reader (Zero link dependency) ----------

#[repr(C)]
struct NvmlUtilization {
    gpu: c_uint,
    memory: c_uint,
}

type FnNvmlInit = unsafe extern "C" fn() -> c_int;
type FnNvmlShutdown = unsafe extern "C" fn() -> c_int;
type FnNvmlGetHandle = unsafe extern "C" fn(c_uint, *mut *mut c_void) -> c_int;
type FnNvmlGetName = unsafe extern "C" fn(*mut c_void, *mut c_char, c_uint) -> c_int;
type FnNvmlGetTemp = unsafe extern "C" fn(*mut c_void, c_uint, *mut c_uint) -> c_int;
type FnNvmlGetUtil = unsafe extern "C" fn(*mut c_void, *mut NvmlUtilization) -> c_int;

pub struct NvidiaGpuReader {
    module: HMODULE,
    device: *mut c_void,
    fn_shutdown: Option<FnNvmlShutdown>,
    fn_get_temp: FnNvmlGetTemp,
    fn_get_util: Option<FnNvmlGetUtil>,
    pub name: String,
}

unsafe impl Send for NvidiaGpuReader {}

impl NvidiaGpuReader {
    pub fn try_open() -> Option<Self> {
        let candidates = [
            "nvml.dll",
            r"C:\Windows\System32\nvml.dll",
            r"C:\Program Files\NVIDIA Corporation\NVSMI\nvml.dll",
        ];
        let mut module: HMODULE = ptr::null_mut();
        for c in candidates {
            let w = wide_null(c);
            module = unsafe { LoadLibraryW(w.as_ptr()) };
            if !module.is_null() {
                break;
            }
        }
        if module.is_null() {
            return None;
        }

        unsafe {
            let init: FnNvmlInit = get_sym(module, b"nvmlInit_v2\0")
                .or_else(|| get_sym(module, b"nvmlInit\0"))?;
            let get_handle: FnNvmlGetHandle = get_sym(module, b"nvmlDeviceGetHandleByIndex_v2\0")
                .or_else(|| get_sym(module, b"nvmlDeviceGetHandleByIndex\0"))?;
            let get_temp: FnNvmlGetTemp = get_sym(module, b"nvmlDeviceGetTemperature\0")?;
            let get_util: Option<FnNvmlGetUtil> =
                get_sym(module, b"nvmlDeviceGetUtilizationRates\0");
            let get_name: Option<FnNvmlGetName> = get_sym(module, b"nvmlDeviceGetName\0");
            let shutdown: Option<FnNvmlShutdown> = get_sym(module, b"nvmlShutdown\0");

            if init() != 0 {
                FreeLibrary(module);
                return None;
            }

            let mut dev: *mut c_void = ptr::null_mut();
            if get_handle(0, &mut dev) != 0 || dev.is_null() {
                if let Some(sd) = shutdown {
                    sd();
                }
                FreeLibrary(module);
                return None;
            }

            let mut name = "NVIDIA GPU".to_string();
            if let Some(gn) = get_name {
                let mut buf = [0i8; 96];
                if gn(dev, buf.as_mut_ptr(), buf.len() as u32) == 0 {
                    if let Ok(s) = CStr::from_ptr(buf.as_ptr()).to_str() {
                        if !s.trim().is_empty() {
                            name = s.trim().to_string();
                        }
                    }
                }
            }

            Some(Self {
                module,
                device: dev,
                fn_shutdown: shutdown,
                fn_get_temp: get_temp,
                fn_get_util: get_util,
                name,
            })
        }
    }

    pub fn read(&self) -> (Option<f32>, u8) {
        let mut temp_u: c_uint = 0;
        let temp = if unsafe { (self.fn_get_temp)(self.device, 0, &mut temp_u) } == 0 {
            Some(temp_u as f32)
        } else {
            None
        };

        let mut load = 0u8;
        if let Some(gu) = self.fn_get_util {
            let mut util = NvmlUtilization { gpu: 0, memory: 0 };
            if unsafe { gu(self.device, &mut util) } == 0 {
                load = util.gpu.min(100) as u8;
            }
        }
        (temp, load)
    }
}

impl Drop for NvidiaGpuReader {
    fn drop(&mut self) {
        unsafe {
            if let Some(sd) = self.fn_shutdown {
                sd();
            }
            if !self.module.is_null() {
                FreeLibrary(self.module);
            }
        }
    }
}

unsafe fn get_sym<T>(module: HMODULE, name_nul: &[u8]) -> Option<T> {
    let ptr = GetProcAddress(module, name_nul.as_ptr());
    ptr.map(|p| std::mem::transmute_copy(&p))
}
