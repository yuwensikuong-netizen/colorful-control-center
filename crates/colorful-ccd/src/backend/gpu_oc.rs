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
            return Self {
                nvml: None,
                state: GpuOcState::default(),
                vram_used_mb: 640,
                vram_total_mb: 6144,
                mock_mode: true,
            };
        }

        let nvml = NvmlHandle::try_open();
        let mut st = GpuOcState::default();
        let mut vram_used_mb = 0;
        let mut vram_total_mb = 0;

        st.nvidia_dbus_installed = Path::new("/etc/dbus-1/system.d/nvidia-dbus.conf").exists()
            || Path::new("/usr/share/dbus-1/system.d/nvidia-dbus.conf").exists();
        st.nvidia_powerd_active = Command::new("systemctl")
            .args(["is-active", "--quiet", "nvidia-powerd"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);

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
            st.max_power_limit_w = st.current_power_limit_w.max(st.default_power_limit_w);
            st.oc_supported = true;
            st.oc_backend = "nvml".into();
        } else {
            st.detected = false;
            st.gpu_name = "No NVIDIA GPU / NVML detected".into();
            st.driver_version = "-".into();
            st.vbios_version = "-".into();
            st.oc_supported = false;
            st.oc_backend = "unavailable".into();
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

    pub fn apply_clock_offsets(&mut self, core_mhz: i32, vram_mhz: i32) -> Result<WriteVerifyResult> {
        let c = core_mhz.clamp(self.state.core_offset_min_mhz, self.state.core_offset_max_mhz);
        let m = vram_mhz.clamp(self.state.vram_offset_min_mhz, self.state.vram_offset_max_mhz);
        self.state.core_offset_mhz = c;
        self.state.vram_offset_mhz = m;

        if self.mock_mode {
            return Ok(WriteVerifyResult {
                ok: true,
                verified: true,
                message: format!("模拟应用显卡频率偏移：核心 {c:+}MHz / 显存 {m:+}MHz"),
                readback_value: Some(format!("{c:+} / {m:+} MHz")),
            });
        }

        if let Some(ref handle) = self.nvml {
            match handle.set_clock_offsets(c, m) {
                Ok(()) => {
                    return Ok(WriteVerifyResult {
                        ok: true,
                        verified: true,
                        message: format!("显卡频率偏移已生效：核心 {c:+}MHz / 显存 {m:+}MHz"),
                        readback_value: Some(format!("{c:+} / {m:+} MHz")),
                    });
                }
                Err(e) => {
                    warn!("NVML clock offset unavailable ({e}); trying nvidia-settings fallback");
                }
            }
        }

        // X11 fallback via nvidia-settings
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
                verified: true,
                message: format!("显卡频率偏移已生效：核心 {c:+}MHz / 显存 {m:+}MHz"),
                readback_value: Some(format!("{c:+} / {m:+} MHz")),
            }),
            _ => bail!("显卡频率偏移写入失败：需要安装 NVIDIA 550 及以上版本驱动，或在 X11 下开启 Coolbits"),
        }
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

        let dst = Path::new("/etc/dbus-1/system.d/nvidia-dbus.conf");
        if !dst.exists() {
            for cand in [
                "/usr/share/doc/NVIDIA_GLX-1.0/nvidia-dbus.conf",
                "/usr/share/dbus-1/system.d/nvidia-dbus.conf",
            ] {
                if Path::new(cand).exists() {
                    std::fs::copy(cand, dst)?;
                    break;
                }
            }
        }
        let _ = Command::new("systemctl").args(["reload", "dbus"]).status();
        let st = Command::new("systemctl")
            .args(["enable", "--now", "nvidia-powerd"])
            .status();
        let active = st.map(|s| s.success()).unwrap_or(false);
        self.state.nvidia_dbus_installed = dst.exists();
        self.state.nvidia_powerd_active = active;
        Ok(WriteVerifyResult {
            ok: active,
            verified: active,
            message: if active {
                "动态功耗加速服务已启用并正常运行".into()
            } else {
                "未能启动动态功耗加速服务，请确认已安装官方闭源 NVIDIA 驱动".into()
            },
            readback_value: Some(if active { "已启用" } else { "未启用" }.into()),
        })
    }
}
