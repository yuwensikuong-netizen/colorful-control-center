//! Module 9: NVIDIA GPU Monitoring, Core/VRAM Clock Offset (NVML + nvidia-settings fallback),
//! and Dynamic Boost (`nvidia-powerd` / D-Bus) diagnostics.
//! Uses dynamic `libloading` against `libnvidia-ml.so.1` so there is zero hard link dependency.

use anyhow::{bail, Result};
use cc_protocol::types::{GpuOcState, WriteVerifyResult};
use libloading::{Library, Symbol};
use std::ffi::{c_char, c_int, c_uint, c_void, CStr};
use std::path::Path;
use std::process::Command;
use tracing::{info, warn};

const NVIDIA_POWERD_BIN: &str = "/usr/bin/nvidia-powerd";
const NVIDIA_DBUS_DST: &str = "/etc/dbus-1/system.d/nvidia-dbus.conf";
const NVIDIA_DBUS_CANDIDATES: [&str; 3] = [
    "/etc/dbus-1/system.d/nvidia-dbus.conf",
    "/usr/share/dbus-1/system.d/nvidia-dbus.conf",
    "/usr/share/doc/NVIDIA_GLX-1.0/nvidia-dbus.conf",
];
const NVIDIA_POWERD_UNIT_PATHS: [&str; 3] = [
    "/etc/systemd/system/nvidia-powerd.service",
    "/usr/lib/systemd/system/nvidia-powerd.service",
    "/lib/systemd/system/nvidia-powerd.service",
];

#[repr(C)]
struct NvmlUtilization {
    gpu: c_uint,
    memory: c_uint,
}

#[repr(C)]
struct NvmlMemory {
    total: u64,
    free: u64,
    used: u64,
}

type NvmlReturn = c_uint;
type NvmlDevice = *mut c_void;
const NVML_SUCCESS: NvmlReturn = 0;

struct NvmlHandle {
    lib: Library,
    device: NvmlDevice,
}

unsafe impl Send for NvmlHandle {}
unsafe impl Sync for NvmlHandle {}

impl NvmlHandle {
    fn try_open() -> Option<Self> {
        let lib = unsafe {
            Library::new("libnvidia-ml.so.1")
                .or_else(|_| Library::new("libnvidia-ml.so"))
                .ok()?
        };
        unsafe {
            let init: Symbol<unsafe extern "C" fn() -> NvmlReturn> =
                lib.get(b"nvmlInit_v2\0").or_else(|_| lib.get(b"nvmlInit\0")).ok()?;
            if init() != NVML_SUCCESS {
                return None;
            }
            let get_dev: Symbol<unsafe extern "C" fn(c_uint, *mut NvmlDevice) -> NvmlReturn> =
                lib.get(b"nvmlDeviceGetHandleByIndex_v2\0")
                    .or_else(|_| lib.get(b"nvmlDeviceGetHandleByIndex\0"))
                    .ok()?;
            let mut dev: NvmlDevice = std::ptr::null_mut();
            if get_dev(0, &mut dev) != NVML_SUCCESS || dev.is_null() {
                return None;
            }
            info!("Attached to NVIDIA GPU via libnvidia-ml.so.1");
            Some(Self { lib, device: dev })
        }
    }

    fn get_string(&self, sym_name: &[u8], device_scoped: bool) -> Option<String> {
        unsafe {
            let mut buf = [0u8; 128];
            let rc = if device_scoped {
                let f: Symbol<unsafe extern "C" fn(NvmlDevice, *mut c_char, c_uint) -> NvmlReturn> =
                    self.lib.get(sym_name).ok()?;
                f(self.device, buf.as_mut_ptr() as *mut c_char, buf.len() as c_uint)
            } else {
                let f: Symbol<unsafe extern "C" fn(*mut c_char, c_uint) -> NvmlReturn> =
                    self.lib.get(sym_name).ok()?;
                f(buf.as_mut_ptr() as *mut c_char, buf.len() as c_uint)
            };
            if rc == NVML_SUCCESS {
                Some(CStr::from_ptr(buf.as_ptr() as *const c_char).to_string_lossy().into_owned())
            } else {
                None
            }
        }
    }

    fn get_power_limit_constraints(&self) -> Option<(f32, f32)> {
        unsafe {
            let f: Symbol<unsafe extern "C" fn(NvmlDevice, *mut c_uint, *mut c_uint) -> NvmlReturn> =
                self.lib.get(b"nvmlDeviceGetPowerManagementLimitConstraints\0").ok()?;
            let mut min_mw: c_uint = 0;
            let mut max_mw: c_uint = 0;
            if f(self.device, &mut min_mw, &mut max_mw) == NVML_SUCCESS && max_mw > 0 {
                Some(((min_mw as f32 / 1000.0).round(), (max_mw as f32 / 1000.0).round()))
            } else {
                None
            }
        }
    }

    fn get_clock_offsets(&self) -> Option<(i32, i32)> {
        unsafe {
            let get_gpc: Symbol<unsafe extern "C" fn(NvmlDevice, *mut c_int) -> NvmlReturn> =
                self.lib.get(b"nvmlDeviceGetGpcClkVfOffset\0").ok()?;
            let get_mem: Symbol<unsafe extern "C" fn(NvmlDevice, *mut c_int) -> NvmlReturn> =
                self.lib.get(b"nvmlDeviceGetMemClkVfOffset\0").ok()?;
            let mut gpc: c_int = 0;
            let mut mem: c_int = 0;
            if get_gpc(self.device, &mut gpc) == NVML_SUCCESS && get_mem(self.device, &mut mem) == NVML_SUCCESS {
                Some((gpc as i32, mem as i32))
            } else {
                None
            }
        }
    }

    fn probe_oc_supported(&self) -> bool {
        unsafe {
            let has_set_gpc = self
                .lib
                .get::<unsafe extern "C" fn(NvmlDevice, c_int) -> NvmlReturn>(b"nvmlDeviceSetGpcClkVfOffset\0")
                .is_ok();
            let has_set_mem = self
                .lib
                .get::<unsafe extern "C" fn(NvmlDevice, c_int) -> NvmlReturn>(b"nvmlDeviceSetMemClkVfOffset\0")
                .is_ok();
            has_set_gpc && has_set_mem && self.get_clock_offsets().is_some()
        }
    }

    fn query_telemetry(&self, st: &mut GpuOcState) -> (u32, u32) {
        let mut vram_used_mb = 0u32;
        let mut vram_total_mb = 0u32;

        unsafe {
            // Temperature (sensor 0 = GPU)
            if let Ok(f) = self.lib.get::<unsafe extern "C" fn(NvmlDevice, c_uint, *mut c_uint) -> NvmlReturn>(b"nvmlDeviceGetTemperature\0") {
                let mut t = 0u32;
                if f(self.device, 0, &mut t) == NVML_SUCCESS {
                    st.temp_c = t;
                }
            }
            // Utilization
            if let Ok(f) = self.lib.get::<unsafe extern "C" fn(NvmlDevice, *mut NvmlUtilization) -> NvmlReturn>(b"nvmlDeviceGetUtilizationRates\0") {
                let mut u = NvmlUtilization { gpu: 0, memory: 0 };
                if f(self.device, &mut u) == NVML_SUCCESS {
                    st.util_pct = u.gpu;
                }
            }
            // Clocks: 0 = Graphics, 2 = Memory
            if let Ok(f) = self.lib.get::<unsafe extern "C" fn(NvmlDevice, c_uint, *mut c_uint) -> NvmlReturn>(b"nvmlDeviceGetClockInfo\0") {
                let mut c = 0u32;
                if f(self.device, 0, &mut c) == NVML_SUCCESS {
                    st.core_clock_mhz = c;
                }
                if f(self.device, 2, &mut c) == NVML_SUCCESS {
                    st.vram_clock_mhz = c;
                }
            }
            // Power draw (mW)
            if let Ok(f) = self.lib.get::<unsafe extern "C" fn(NvmlDevice, *mut c_uint) -> NvmlReturn>(b"nvmlDeviceGetPowerUsage\0") {
                let mut mw = 0u32;
                if f(self.device, &mut mw) == NVML_SUCCESS {
                    st.power_w = ((mw as f32 / 1000.0) * 10.0).round() / 10.0;
                }
            }
            // Power limits
            if let Ok(f) = self.lib.get::<unsafe extern "C" fn(NvmlDevice, *mut c_uint) -> NvmlReturn>(b"nvmlDeviceGetEnforcedPowerLimit\0") {
                let mut mw = 0u32;
                if f(self.device, &mut mw) == NVML_SUCCESS {
                    st.current_power_limit_w = (mw as f32 / 1000.0).round();
                }
            }
            if let Ok(f) = self.lib.get::<unsafe extern "C" fn(NvmlDevice, *mut c_uint) -> NvmlReturn>(b"nvmlDeviceGetPowerManagementDefaultLimit\0") {
                let mut mw = 0u32;
                if f(self.device, &mut mw) == NVML_SUCCESS {
                    st.default_power_limit_w = (mw as f32 / 1000.0).round();
                }
            }
            // Performance state (P0..P12)
            if let Ok(f) = self.lib.get::<unsafe extern "C" fn(NvmlDevice, *mut c_uint) -> NvmlReturn>(b"nvmlDeviceGetPerformanceState\0") {
                let mut ps = 0u32;
                if f(self.device, &mut ps) == NVML_SUCCESS {
                    st.pstate = format!("P{ps}");
                }
            }
            // Memory info
            if let Ok(f) = self.lib.get::<unsafe extern "C" fn(NvmlDevice, *mut NvmlMemory) -> NvmlReturn>(b"nvmlDeviceGetMemoryInfo\0") {
                let mut mem = NvmlMemory { total: 0, free: 0, used: 0 };
                if f(self.device, &mut mem) == NVML_SUCCESS {
                    vram_used_mb = (mem.used / (1024 * 1024)) as u32;
                    vram_total_mb = (mem.total / (1024 * 1024)) as u32;
                }
            }
        }
        if let Some((_, max_w)) = self.get_power_limit_constraints() {
            st.max_power_limit_w = max_w;
        } else if st.max_power_limit_w == 0.0 {
            st.max_power_limit_w = st.current_power_limit_w.max(st.default_power_limit_w);
        }
        if let Some((gpc, mem)) = self.get_clock_offsets() {
            st.core_offset_mhz = gpc;
            st.vram_offset_mhz = mem;
        }
        (vram_used_mb, vram_total_mb)
    }

    fn set_clock_offsets(&self, core_mhz: i32, vram_mhz: i32) -> Result<()> {
        unsafe {
            let set_gpc: Symbol<unsafe extern "C" fn(NvmlDevice, c_int) -> NvmlReturn> =
                self.lib.get(b"nvmlDeviceSetGpcClkVfOffset\0")?;
            let set_mem: Symbol<unsafe extern "C" fn(NvmlDevice, c_int) -> NvmlReturn> =
                self.lib.get(b"nvmlDeviceSetMemClkVfOffset\0")?;
            let rc1 = set_gpc(self.device, core_mhz as c_int);
            let rc2 = set_mem(self.device, vram_mhz as c_int);
            if rc1 != NVML_SUCCESS || rc2 != NVML_SUCCESS {
                bail!("NVML offset returned rc_core={rc1}, rc_mem={rc2}");
            }
            Ok(())
        }
    }
}

/// Evaluate Dynamic Boost support truthfully: requires `/usr/bin/nvidia-powerd`, a systemd unit,
/// and either an installed or installable `nvidia-dbus.conf` (or already-active service).
pub(crate) fn probe_dynamic_boost_support(
    has_bin: bool,
    has_unit: bool,
    has_dbus_any: bool,
    is_active: bool,
) -> bool {
    is_active || (has_bin && has_unit && has_dbus_any)
}

fn has_nvidia_powerd_unit() -> bool {
    NVIDIA_POWERD_UNIT_PATHS.iter().any(|p| Path::new(p).exists())
}

fn has_nvidia_dbus_installed() -> bool {
    Path::new("/etc/dbus-1/system.d/nvidia-dbus.conf").exists()
        || Path::new("/usr/share/dbus-1/system.d/nvidia-dbus.conf").exists()
}

fn find_nvidia_dbus_source() -> Option<&'static str> {
    NVIDIA_DBUS_CANDIDATES.into_iter().find(|p| Path::new(p).exists())
}

/// X11 fallback for GPU clock offsets — designed to run OUTSIDE the global engine mutex.
pub fn apply_gpu_oc_nvidia_settings(c: i32, m: i32) -> Result<WriteVerifyResult> {
    let out = crate::backend::energy_save::x11_cmd("nvidia-settings")
        .args([
            "-a",
            &format!("[gpu:0]/GPUGraphicsClockOffsetAllPerformanceLevels={c}"),
            "-a",
            &format!("[gpu:0]/GPUMemoryTransferRateOffsetAllPerformanceLevels={m}"),
        ])
        .output();
    match out {
        Ok(o) if o.status.success() => Ok(WriteVerifyResult {
            ok: true,
            verified: false, // nvidia-settings command succeeded without NVML readback
            message: format!("显卡频率偏移已通过 nvidia-settings 下发：核心 {c:+}MHz / 显存 {m:+}MHz"),
            readback_value: Some(format!("{c:+} / {m:+} MHz")),
        }),
        _ => bail!("显卡频率偏移写入失败：需要安装 NVIDIA 550 及以上版本驱动，或在 X11 下开启 Coolbits"),
    }
}

/// Blocking repair helper for `nvidia-powerd` — designed to run OUTSIDE the global engine mutex.
/// Returns `(WriteVerifyResult, dbus_installed, powerd_active)`.
pub fn fix_nvidia_powerd_blocking() -> Result<(WriteVerifyResult, bool, bool)> {
    let mut missing = Vec::new();
    if !Path::new(NVIDIA_POWERD_BIN).exists() {
        missing.push(NVIDIA_POWERD_BIN);
    }
    if !has_nvidia_powerd_unit() {
        missing.push("nvidia-powerd.service systemd 单元");
    }
    let dbus_src = find_nvidia_dbus_source();
    if dbus_src.is_none() {
        missing.push("nvidia-dbus.conf D-Bus 策略文件");
    }
    if !missing.is_empty() {
        bail!(
            "当前系统驱动包缺少动态功耗加速所需文件（{}），无法自动修复 nvidia-powerd",
            missing.join("、")
        );
    }

    let dst = Path::new(NVIDIA_DBUS_DST);
    if !dst.exists() {
        if let Some(src) = dbus_src {
            if src != NVIDIA_DBUS_DST {
                std::fs::copy(src, dst)?;
            }
        }
    }

    if let Err(e) = Command::new("systemctl").args(["reload", "dbus"]).status() {
        warn!("systemctl reload dbus failed: {e}");
    }
    let st = Command::new("systemctl")
        .args(["enable", "--now", "nvidia-powerd"])
        .status()?;
    let active = st.success()
        && Command::new("systemctl")
            .args(["is-active", "--quiet", "nvidia-powerd"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
    let dbus_installed = has_nvidia_dbus_installed();

    let res = WriteVerifyResult {
        ok: active,
        verified: active,
        message: if active {
            "动态功耗加速服务已启用并正常运行".into()
        } else {
            "未能启动 nvidia-powerd 服务，请检查 journalctl -u nvidia-powerd 日志".into()
        },
        readback_value: Some(if active { "已启用" } else { "未启用" }.into()),
    };
    Ok((res, dbus_installed, active))
}

pub struct GpuOcController {
    nvml: Option<NvmlHandle>,
    pub state: GpuOcState,
    pub vram_used_mb: u32,
    pub vram_total_mb: u32,
    pub mock_mode: bool,
}

impl GpuOcController {
    pub fn probe(mock_mode: bool) -> Self {
        if mock_mode {
            let mut st = GpuOcState::default();
            st.detected = true;
            st.gpu_name = "NVIDIA GeForce RTX 3060 Laptop GPU (Simulated)".into();
            st.driver_version = "560.35.03".into();
            st.vbios_version = "94.06.25.00.8B".into();
            st.pstate = "P8".into();
            st.base_clock_mhz = 900;
            st.boost_clock_mhz = 1702;
            st.default_power_limit_w = 110.0;
            st.current_power_limit_w = 110.0;
            st.max_power_limit_w = 140.0;
            st.oc_supported = true;
            st.oc_backend = "mock".into();
            st.dynamic_boost_supported = true;
            st.nvidia_powerd_active = true;
            st.nvidia_dbus_installed = true;
            return Self {
                nvml: None,
                state: st,
                vram_used_mb: 640,
                vram_total_mb: 6144,
                mock_mode: true,
            };
        }

        let nvml = NvmlHandle::try_open();
        let mut st = GpuOcState::default();
        let mut vram_used_mb = 0;
        let mut vram_total_mb = 0;

        let has_bin = Path::new(NVIDIA_POWERD_BIN).exists();
        let has_unit = has_nvidia_powerd_unit();
        let has_dbus_any = find_nvidia_dbus_source().is_some();
        st.nvidia_dbus_installed = has_nvidia_dbus_installed();
        st.nvidia_powerd_active = Command::new("systemctl")
            .args(["is-active", "--quiet", "nvidia-powerd"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        st.dynamic_boost_supported =
            probe_dynamic_boost_support(has_bin, has_unit, has_dbus_any, st.nvidia_powerd_active);

        if let Some(ref handle) = nvml {
            st.detected = true;
            st.gpu_name = handle
                .get_string(b"nvmlDeviceGetName\0", true)
                .unwrap_or_else(|| "NVIDIA GPU".into());
            st.driver_version = handle
                .get_string(b"nvmlSystemGetDriverVersion\0", false)
                .unwrap_or_else(|| "Unknown".into());
            st.vbios_version = handle
                .get_string(b"nvmlDeviceGetVbiosVersion\0", true)
                .unwrap_or_else(|| "Unknown".into());
            let (u, t) = handle.query_telemetry(&mut st);
            vram_used_mb = u;
            vram_total_mb = t;
            if let Some((_, max_w)) = handle.get_power_limit_constraints() {
                st.max_power_limit_w = max_w;
            } else {
                st.max_power_limit_w = st.current_power_limit_w.max(st.default_power_limit_w);
            }
            if handle.probe_oc_supported() {
                st.oc_supported = true;
                st.oc_backend = "nvml".into();
            } else {
                st.oc_supported = false;
                st.oc_backend = "unavailable".into();
            }
        } else {
            st.detected = false;
            st.gpu_name = "No NVIDIA GPU / NVML detected".into();
            st.driver_version = "-".into();
            st.vbios_version = "-".into();
            st.oc_supported = false;
            st.oc_backend = "unavailable".into();
            st.dynamic_boost_supported = false;
        }

        Self {
            nvml,
            state: st,
            vram_used_mb,
            vram_total_mb,
            mock_mode: false,
        }
    }

    pub fn refresh(&mut self) {
        if self.mock_mode {
            return;
        }
        if let Some(ref handle) = self.nvml {
            let (u, t) = handle.query_telemetry(&mut self.state);
            self.vram_used_mb = u;
            self.vram_total_mb = t;
        }
    }

    pub fn clamp_offsets(&self, core_mhz: i32, vram_mhz: i32) -> (i32, i32) {
        (
            core_mhz.clamp(self.state.core_offset_min_mhz, self.state.core_offset_max_mhz),
            vram_mhz.clamp(self.state.vram_offset_min_mhz, self.state.vram_offset_max_mhz),
        )
    }

    /// Fast in-process NVML path (safe under short lock). Returns `Ok(Some(res))` if handled
    /// (mock or NVML succeeded), or `Ok(None)` if caller should try `nvidia-settings` outside lock.
    pub fn try_apply_clock_offsets_fast(&mut self, core_mhz: i32, vram_mhz: i32) -> Result<Option<WriteVerifyResult>> {
        let (c, m) = self.clamp_offsets(core_mhz, vram_mhz);

        if self.mock_mode {
            self.state.core_offset_mhz = c;
            self.state.vram_offset_mhz = m;
            return Ok(Some(WriteVerifyResult {
                ok: true,
                verified: true,
                message: format!("模拟应用显卡频率偏移：核心 {c:+}MHz / 显存 {m:+}MHz"),
                readback_value: Some(format!("{c:+} / {m:+} MHz")),
            }));
        }

        if let Some(ref handle) = self.nvml {
            match handle.set_clock_offsets(c, m) {
                Ok(()) => {
                    // Only update memory state AFTER hardware write succeeds, preferring real NVML readback
                    let (rb_c, rb_m, verified) = match handle.get_clock_offsets() {
                        Some((gc, gm)) => (gc, gm, gc == c && gm == m),
                        None => (c, m, false),
                    };
                    self.state.core_offset_mhz = rb_c;
                    self.state.vram_offset_mhz = rb_m;
                    return Ok(Some(WriteVerifyResult {
                        ok: true,
                        verified,
                        message: if verified {
                            format!("显卡频率偏移已生效并校验：核心 {rb_c:+}MHz / 显存 {rb_m:+}MHz")
                        } else {
                            format!("显卡频率偏移已下发，读回为：核心 {rb_c:+}MHz / 显存 {rb_m:+}MHz")
                        },
                        readback_value: Some(format!("{rb_c:+} / {rb_m:+} MHz")),
                    }));
                }
                Err(e) => {
                    warn!("NVML clock offset unavailable ({e}); will try nvidia-settings fallback");
                }
            }
        }
        Ok(None)
    }

    pub fn commit_external_clock_offsets(&mut self, c: i32, m: i32) {
        self.state.core_offset_mhz = c;
        self.state.vram_offset_mhz = m;
    }

    pub fn apply_clock_offsets(&mut self, core_mhz: i32, vram_mhz: i32) -> Result<WriteVerifyResult> {
        if let Some(res) = self.try_apply_clock_offsets_fast(core_mhz, vram_mhz)? {
            return Ok(res);
        }
        let (c, m) = self.clamp_offsets(core_mhz, vram_mhz);
        let res = apply_gpu_oc_nvidia_settings(c, m)?;
        self.commit_external_clock_offsets(c, m);
        Ok(res)
    }

    pub fn fix_nvidia_powerd(&mut self) -> Result<WriteVerifyResult> {
        if self.mock_mode {
            self.state.nvidia_dbus_installed = true;
            self.state.nvidia_powerd_active = true;
            return Ok(WriteVerifyResult {
                ok: true,
                verified: true,
                message: "模拟修复动态功耗加速服务完成".into(),
                readback_value: Some("已启用".into()),
            });
        }
        let (res, dbus_installed, active) = fix_nvidia_powerd_blocking()?;
        self.state.nvidia_dbus_installed = dbus_installed;
        self.state.nvidia_powerd_active = active;
        Ok(res)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_gpu_oc_write_does_not_mutate_memory_state() {
        let mut ctrl = GpuOcController {
            nvml: None,
            state: GpuOcState::default(),
            vram_used_mb: 0,
            vram_total_mb: 0,
            mock_mode: false,
        };
        assert_eq!(ctrl.state.core_offset_mhz, 0);
        assert_eq!(ctrl.state.vram_offset_mhz, 0);

        // Without NVML or working nvidia-settings, apply must fail and leave offsets untouched at 0/0
        let res = ctrl.try_apply_clock_offsets_fast(120, 400).unwrap();
        assert!(res.is_none());
        assert_eq!(ctrl.state.core_offset_mhz, 0);
        assert_eq!(ctrl.state.vram_offset_mhz, 0);
    }

    #[test]
    fn dynamic_boost_support_requires_unit_and_dbus_when_inactive() {
        assert!(!probe_dynamic_boost_support(true, false, false, false));
        assert!(!probe_dynamic_boost_support(true, true, false, false));
        assert!(!probe_dynamic_boost_support(false, true, true, false));
        assert!(probe_dynamic_boost_support(true, true, true, false));
        assert!(probe_dynamic_boost_support(true, false, false, true));
    }
}
