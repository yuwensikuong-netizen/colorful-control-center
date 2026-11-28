//! Direct Linux `/dev/hidraw*` HID Feature Report driver for:
//! - ITE 8910 Per-Key RGB Keyboard (`048D:8910`, 16-byte Feature Report 0xCC)
//! - ITE 8297 Lightbar / LOGO (`048D:8297`, 64-byte Feature Report 0xCC)
//! Zero external C library dependencies; uses kernel `HIDIOCSFEATURE` ioctl directly.

use anyhow::{bail, Context, Result};
use cc_protocol::hid_led::*;
use cc_protocol::types::*;
use std::fs::{self, File, OpenOptions};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use tracing::{debug, info, warn};

const fn hidiocsfeature(len: usize) -> libc::c_ulong {
    // _IOC(_IOC_WRITE | _IOC_READ, 'H', 0x06, len)
    ((3u32 << 30) | (((len as u32) & 0x3fff) << 16) | ((b'H' as u32) << 8) | 0x06) as libc::c_ulong
}

pub struct HidRgbDevices {
    pub perkey_path: Option<PathBuf>,
    pub lightbar_path: Option<PathBuf>,
}

impl HidRgbDevices {
    pub fn probe() -> Self {
        let mut perkey_path = None;
        let mut lightbar_path = None;

        if let Ok(entries) = fs::read_dir("/sys/class/hidraw") {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                let uevent_path = entry.path().join("device/uevent");
                if let Ok(uevent) = fs::read_to_string(&uevent_path) {
                    // Format: HID_ID=0003:0000048D:00008910
                    let upper = uevent.to_uppercase();
                    if upper.contains("048D:00008910") {
                        let dev = PathBuf::from("/dev").join(&name);
                        info!("Detected ITE 8910 Per-Key RGB keyboard at {}", dev.display());
                        perkey_path = Some(dev);
                    } else if upper.contains("048D:00008297") {
                        let dev = PathBuf::from("/dev").join(&name);
                        info!("Detected ITE 8297 Lightbar/LOGO controller at {}", dev.display());
                        lightbar_path = Some(dev);
                    }
                }
            }
        }

        Self {
            perkey_path,
            lightbar_path,
        }
    }

    /// Re-scan `/sys/class/hidraw` after S3/S0ix resume in case USB HID nodes re-enumerated.
    pub fn reprobe(&mut self) {
        let fresh = Self::probe();
        self.perkey_path = fresh.perkey_path;
        self.lightbar_path = fresh.lightbar_path;
    }

    fn open_hidraw(path: &Path) -> Result<File> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .with_context(|| format!("Failed to open {}", path.display()))
    }

    fn send_feature_fd<const N: usize>(file: &File, path: &Path, report: &[u8; N]) -> Result<()> {
        let mut buf = *report;
        let ret = unsafe {
            libc::ioctl(
                file.as_raw_fd(),
                hidiocsfeature(N),
                buf.as_mut_ptr() as *mut libc::c_void,
            )
        };
        if ret < 0 {
            bail!(
                "HIDIOCSFEATURE({N}) on {} failed: {}",
                path.display(),
                std::io::Error::last_os_error()
            );
        }
        debug!("Sent {N}-byte HID feature report to {} (cmd=0x{:02x})", path.display(), report[1]);
        Ok(())
    }

    pub fn apply_perkey_state(&self, state: &KeyboardLedState) -> Result<bool> {
        let Some(ref path) = self.perkey_path else {
            return Ok(false);
        };
        let file = Self::open_hidraw(path)?;

        // 1. Power & brightness
        let pwr = ite8910_set_power_brightness(state.enabled, state.brightness, state.speed);
        Self::send_feature_fd(&file, path, &pwr)?;

        if !state.enabled || state.brightness == 0 {
            return Ok(true);
        }

        // 2. Boot override
        let boot = ite8910_set_boot_override(state.override_boot_effect);
        if let Err(e) = Self::send_feature_fd(&file, path, &boot) {
            warn!("Per-key boot override write failed: {e}");
        }

        // 3. Effect or static per-key colors (reuse single open fd across all key packets)
        match state.effect {
            LedEffect::Static => {
                Self::send_feature_fd(&file, path, &ite8910_init_static_mode())?;
                let mut key_failures = 0usize;
                if state.per_key_colors.is_empty() {
                    for key_idx in 0u8..128u8 {
                        if let Err(e) = Self::send_feature_fd(&file, path, &ite8910_set_key_color(key_idx, state.left)) {
                            key_failures += 1;
                            if key_failures == 1 {
                                warn!("Per-key static color write failed at key {key_idx}: {e}");
                            }
                        }
                    }
                } else {
                    for (&key_idx, &color) in &state.per_key_colors {
                        if let Err(e) = Self::send_feature_fd(&file, path, &ite8910_set_key_color(key_idx, color)) {
                            key_failures += 1;
                            if key_failures == 1 {
                                warn!("Per-key static color write failed at key {key_idx}: {e}");
                            }
                        }
                    }
                }
                if key_failures > 0 {
                    bail!("逐键 RGB 有 {key_failures} 个按键颜色写入失败");
                }
            }
            eff => {
                let pkt = ite8910_set_effect(eff, state.left, true, state.speed);
                Self::send_feature_fd(&file, path, &pkt)?;
            }
        }
        Ok(true)
    }

    pub fn apply_lightbar_state(&self, lb: &LightbarState) -> Result<bool> {
        let Some(ref path) = self.lightbar_path else {
            return Ok(false);
        };
        let file = Self::open_hidraw(path)?;
        if !lb.enabled || lb.brightness == 0 {
            Self::send_feature_fd(&file, path, &ite8297_set_off())?;
            return Ok(true);
        }
        Self::send_feature_fd(&file, path, &ite8297_set_brightness(lb.brightness))?;
        let eff = ite8297_set_effect(lb.effect, lb.speed, lb.color, 0);
        Self::send_feature_fd(&file, path, &eff)?;
        Ok(true)
    }
}
