//! Linux /dev/colorful_clevo IOCTL backend matching `driver/colorful_clevo_uapi.h`.

use anyhow::{bail, Context, Result};
use cc_protocol::dchu::*;
use cc_protocol::types::*;
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use tracing::{debug, info, warn};

pub const DEV_PATH: &str = "/dev/colorful_clevo";

pub const CAP_ACPI_DSM: u32 = 1 << 0;
pub const CAP_WMI_WMBB: u32 = 1 << 1;
#[allow(dead_code)]
pub const CAP_WMI_EVENTS: u32 = 1 << 2;
#[allow(dead_code)]
pub const CAP_HWMON: u32 = 1 << 3;
#[allow(dead_code)]
pub const CAP_LEDS: u32 = 1 << 4;

#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct ColorfulDchuIntReq {
    pub command: u32,
    pub in_data: u32,
    pub out_data: u32,
    pub status: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ColorfulDchuBufReq {
    pub command: u32,
    pub in_len: u32,
    pub out_len: u32,
    pub status: u32,
    pub in_buf: [u8; 256],
    pub out_buf: [u8; 256],
}

impl Default for ColorfulDchuBufReq {
    fn default() -> Self {
        Self {
            command: 0,
            in_len: 0,
            out_len: 0,
            status: 0,
            in_buf: [0; 256],
            out_buf: [0; 256],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ColorfulDriverInfo {
    pub api_version: u32,
    pub capabilities: u32,
    pub dmi_vendor: [u8; 64],
    pub dmi_product: [u8; 64],
    pub dmi_board: [u8; 64],
    pub dmi_bios_version: [u8; 32],
}

impl Default for ColorfulDriverInfo {
    fn default() -> Self {
        Self {
            api_version: 0,
            capabilities: 0,
            dmi_vendor: [0; 64],
            dmi_product: [0; 64],
            dmi_board: [0; 64],
            dmi_bios_version: [0; 32],
        }
    }
}

#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct ColorfulFnEvent {
    pub timestamp_ns: u64,
    pub raw_code: u32,
    pub event_id: u8,
    pub event_data: u8,
    pub reserved: u16,
}

// Linux _IOC encoding: dir(2) | size(14) | type(8) | nr(8)
const fn ioc(dir: u32, ty: u8, nr: u8, size: usize) -> libc::c_ulong {
    (((dir) << 30) | (((size as u32) & 0x3fff) << 16) | ((ty as u32) << 8) | (nr as u32)) as libc::c_ulong
}

const IOC_READ: u32 = 2;
const IOC_WRITE: u32 = 1;
const IOC_RW: u32 = IOC_READ | IOC_WRITE;
const MAGIC: u8 = b'C';

const IOC_GET_INFO: libc::c_ulong = ioc(IOC_READ, MAGIC, 0x01, std::mem::size_of::<ColorfulDriverInfo>());
const IOC_GET_INT: libc::c_ulong = ioc(IOC_RW, MAGIC, 0x02, std::mem::size_of::<ColorfulDchuIntReq>());
const IOC_SET_INT: libc::c_ulong = ioc(IOC_RW, MAGIC, 0x03, std::mem::size_of::<ColorfulDchuIntReq>());
const IOC_GET_BUF: libc::c_ulong = ioc(IOC_RW, MAGIC, 0x04, std::mem::size_of::<ColorfulDchuBufReq>());
const IOC_SET_BUF: libc::c_ulong = ioc(IOC_RW, MAGIC, 0x05, std::mem::size_of::<ColorfulDchuBufReq>());
const IOC_SET_BUF_EX: libc::c_ulong = ioc(IOC_RW, MAGIC, 0x06, std::mem::size_of::<ColorfulDchuBufReq>());

fn cstr_bytes(buf: &[u8]) -> String {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).trim().to_string()
}

pub struct AcpiIoctlBackend {
    file: File,
    pub info: ColorfulDriverInfo,
    pub write_guard_active: bool,
    pub write_guard_reason: String,
}

impl AcpiIoctlBackend {
    pub fn open(force_write: bool) -> Result<Self> {
        if !Path::new(DEV_PATH).exists() {
            bail!("{DEV_PATH} does not exist (colorful_clevo_acpi kernel module not loaded)");
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(DEV_PATH)
            .with_context(|| format!("Failed to open {DEV_PATH}"))?;

        let mut info = ColorfulDriverInfo::default();
        let ret = unsafe { libc::ioctl(file.as_raw_fd(), IOC_GET_INFO, &mut info as *mut _) };
        if ret < 0 {
            bail!("COLORFUL_IOC_GET_INFO failed: {}", std::io::Error::last_os_error());
        }

        let vendor = cstr_bytes(&info.dmi_vendor).to_lowercase();
        let product = cstr_bytes(&info.dmi_product).to_lowercase();
        let board = cstr_bytes(&info.dmi_board).to_lowercase();

        let known_chassis = vendor.contains("colorful")
            || vendor.contains("clevo")
            || vendor.contains("notebook")
            || product.contains("x15")
            || product.contains("x16")
            || product.contains("x17")
            || product.contains("p15")
            || product.contains("np50")
            || product.contains("np70")
            || product.contains("nh5")
            || board.contains("np50")
            || board.contains("np70")
            || board.contains("x15")
            || (info.capabilities & CAP_ACPI_DSM) != 0
            || (info.capabilities & CAP_WMI_WMBB) != 0;

        let (write_guard_active, write_guard_reason) = if force_write || known_chassis {
            (false, String::new())
        } else {
            (
                true,
                format!(
                    "Unverified chassis ({} / {}); EC writes blocked for safety. Pass --force-write to override.",
                    cstr_bytes(&info.dmi_vendor),
                    cstr_bytes(&info.dmi_product)
                ),
            )
        };

        info!(
            "Opened {DEV_PATH}: api={}, caps=0x{:x}, vendor={}, product={}, board={}, guard={}",
            info.api_version,
            info.capabilities,
            cstr_bytes(&info.dmi_vendor),
            cstr_bytes(&info.dmi_product),
            cstr_bytes(&info.dmi_board),
            write_guard_active
        );

        let backend = Self {
            file,
            info,
            write_guard_active,
            write_guard_reason,
        };
        // Initialize WMI subsystem (CMD 70) just like Windows Control Center does at startup
        let _ = backend.get_int(CMD_INIT_WMI);
        Ok(backend)
    }

    pub fn dmi_strings(&self) -> (String, String, String, String) {
        (
            cstr_bytes(&self.info.dmi_vendor),
            cstr_bytes(&self.info.dmi_product),
            cstr_bytes(&self.info.dmi_board),
            cstr_bytes(&self.info.dmi_bios_version),
        )
    }

    pub fn backend_mode_label(&self) -> String {
        if (self.info.capabilities & CAP_ACPI_DSM) != 0 {
            "acpi_dsm".into()
        } else if (self.info.capabilities & CAP_WMI_WMBB) != 0 {
            "wmi_wmbb".into()
        } else {
            "diagnostic".into()
        }
    }

    fn ensure_write_allowed(&self) -> Result<()> {
        if self.write_guard_active {
            bail!("{}", self.write_guard_reason);
        }
        Ok(())
    }

    pub fn get_int(&self, command: u32) -> Result<u32> {
        let mut req = ColorfulDchuIntReq {
            command,
            ..Default::default()
        };
        let ret = unsafe { libc::ioctl(self.file.as_raw_fd(), IOC_GET_INT, &mut req as *mut _) };
        if ret < 0 {
            bail!("GET_INT({command}) ioctl failed: {}", std::io::Error::last_os_error());
        }
        debug!("DCHU GET_INT({command}) -> 0x{:08x}", req.out_data);
        Ok(req.out_data)
    }

    pub fn set_int(&self, command: u32, data: u32) -> Result<u32> {
        self.ensure_write_allowed()?;
        let mut req = ColorfulDchuIntReq {
            command,
            in_data: data,
            ..Default::default()
        };
        let ret = unsafe { libc::ioctl(self.file.as_raw_fd(), IOC_SET_INT, &mut req as *mut _) };
        if ret < 0 {
            bail!("SET_INT({command}, 0x{data:08x}) ioctl failed: {}", std::io::Error::last_os_error());
        }
        debug!("DCHU SET_INT({command}, 0x{data:08x}) -> 0x{:08x}", req.out_data);
        Ok(req.out_data)
    }

    pub fn get_buf(&self, command: u32) -> Result<[u8; 256]> {
        let mut req = ColorfulDchuBufReq {
            command,
            ..Default::default()
        };
        let ret = unsafe { libc::ioctl(self.file.as_raw_fd(), IOC_GET_BUF, &mut req as *mut _) };
        if ret < 0 {
            bail!("GET_BUF({command}) ioctl failed: {}", std::io::Error::last_os_error());
        }
        Ok(req.out_buf)
    }

    pub fn set_buf_ex(&self, command: u32, payload: &[u8]) -> Result<[u8; 256]> {
        self.ensure_write_allowed()?;
        let mut req = ColorfulDchuBufReq {
            command,
            in_len: payload.len().min(256) as u32,
            ..Default::default()
        };
        let n = payload.len().min(256);
        req.in_buf[..n].copy_from_slice(&payload[..n]);
        let ret = unsafe { libc::ioctl(self.file.as_raw_fd(), IOC_SET_BUF_EX, &mut req as *mut _) };
        if ret < 0 {
            let err = std::io::Error::last_os_error();
            // Only fall back to legacy IOC_SET_BUF if the kernel module doesn't recognize IOC_SET_BUF_EX;
            // preserve real firmware errors such as EOPNOTSUPP (0x80000002) and EIO (0xFFFFFFFF).
            if matches!(err.raw_os_error(), Some(libc::ENOTTY) | Some(libc::ENOSYS)) {
                let ret2 = unsafe { libc::ioctl(self.file.as_raw_fd(), IOC_SET_BUF, &mut req as *mut _) };
                if ret2 < 0 {
                    bail!("SET_BUF({command}) ioctl failed: {}", std::io::Error::last_os_error());
                }
            } else {
                bail!("SET_BUF_EX({command}) ioctl failed: {err}");
            }
        }
        Ok(req.out_buf)
    }

    /// Open a separate blocking read handle on /dev/colorful_clevo for Fn hotkey interrupt stream.
    pub fn open_event_stream() -> Option<File> {
        OpenOptions::new().read(true).open(DEV_PATH).ok()
    }

    pub fn read_next_event(file: &mut File) -> Result<ColorfulFnEvent> {
        let mut raw = [0u8; std::mem::size_of::<ColorfulFnEvent>()];
        file.read_exact(&mut raw)?;
        let ev: ColorfulFnEvent = unsafe { std::ptr::read_unaligned(raw.as_ptr() as *const _) };
        Ok(ev)
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(write_guard_active: bool, write_guard_reason: impl Into<String>) -> Self {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/null")
            .expect("open /dev/null for test backend");
        Self {
            file,
            info: ColorfulDriverInfo::default(),
            write_guard_active,
            write_guard_reason: write_guard_reason.into(),
        }
    }
}

/// Sync Linux standard ACPI platform_profile if kernel exposes it.
/// Returns `None` if `/sys/firmware/acpi/platform_profile` does not exist on this system,
/// `Some(true)` if write and readback match the requested profile, or `Some(false)` otherwise.
pub fn sync_linux_platform_profile(mode: PowerMode) -> Option<bool> {
    let p = Path::new("/sys/firmware/acpi/platform_profile");
    if !p.exists() {
        return None;
    }
    let target = mode.to_platform_profile();
    if let Err(e) = std::fs::write(p, target) {
        warn!("Could not update platform_profile to '{target}': {e}");
        return Some(false);
    }
    match std::fs::read_to_string(p) {
        Ok(rb) => Some(rb.trim() == target),
        Err(e) => {
            warn!("Could not read back platform_profile: {e}");
            Some(false)
        }
    }
}
