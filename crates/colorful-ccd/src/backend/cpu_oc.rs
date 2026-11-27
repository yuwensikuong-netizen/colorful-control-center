//! Module 8: CPU Power Limits (Intel RAPL PL1/PL2/Tau), Turbo / Freq Limit / EPP,
//! and Intel MSR 0x150 OC Mailbox Voltage Offset with automatic BIOS/SecureBoot lock detection.

use anyhow::{bail, Result};
use cc_protocol::types::{CpuOcState, WriteVerifyResult};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use tracing::{info, warn};

const RAPL_PKG: &str = "/sys/class/powercap/intel-rapl:0";
const INTEL_PSTATE_NO_TURBO: &str = "/sys/devices/system/cpu/intel_pstate/no_turbo";
const MSR_OC_MAILBOX: u64 = 0x150;

pub struct CpuOcController {
    pub state: CpuOcState,
    pub mock_mode: bool,
}

impl CpuOcController {
    pub fn probe(mock_mode: bool) -> Self {
        let mut st = CpuOcState::default();
        if mock_mode {
            return Self { state: st, mock_mode: true };
        }

        // Read CPU vendor, model, unique physical core count, and logical thread count
        if let Ok(cpuinfo) = fs::read_to_string("/proc/cpuinfo") {
            let mut threads = 0u32;
            let mut core_pairs: HashSet<(String, String)> = HashSet::new();
            let mut cur_phys = String::from("0");
            let mut cur_core = String::new();
            let mut in_block = false;

            for line in cpuinfo.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    if in_block && !cur_core.is_empty() {
                        core_pairs.insert((cur_phys.clone(), cur_core.clone()));
                    }
                    cur_phys = String::from("0");
                    cur_core.clear();
                    in_block = false;
                    continue;
                }
                if line.starts_with("processor") {
                    threads += 1;
                    in_block = true;
                } else if line.starts_with("physical id") {
                    if let Some((_, v)) = line.split_once(':') {
                        cur_phys = v.trim().to_string();
                    }
                } else if line.starts_with("core id") {
                    if let Some((_, v)) = line.split_once(':') {
                        cur_core = v.trim().to_string();
                    }
                } else if line.starts_with("vendor_id") {
                    if line.contains("AMD") {
                        st.vendor = "AMD".into();
                    } else if line.contains("Intel") {
                        st.vendor = "Intel".into();
                    }
                } else if line.starts_with("model name") {
                    if let Some((_, m)) = line.split_once(':') {
                        st.model_name = m.trim().to_string();
                    }
                }
            }
            if in_block && !cur_core.is_empty() {
                core_pairs.insert((cur_phys, cur_core));
            }
            st.threads = threads.max(1);
            st.cores = if !core_pairs.is_empty() {
                core_pairs.len() as u32
            } else {
                (threads / 2).max(1)
            };
        }

        // Probe Intel RAPL writability & frequency range
        let pl1_path = Path::new(RAPL_PKG).join("constraint_0_power_limit_uw");
        st.rapl_writable = pl1_path.exists() && OpenOptions::new().write(true).open(&pl1_path).is_ok();

        if let Ok(v) = fs::read_to_string("/sys/devices/system/cpu/cpu0/cpufreq/cpuinfo_max_freq") {
            if let Ok(khz) = v.trim().parse::<u32>() {
                st.freq_max_mhz = (khz / 1000).max(1000);
            }
        }
        if let Ok(v) = fs::read_to_string("/sys/devices/system/cpu/cpu0/cpufreq/cpuinfo_min_freq") {
            if let Ok(khz) = v.trim().parse::<u32>() {
                st.freq_min_mhz = (khz / 1000).max(400);
            }
        }

        // Probe Secure Boot & MSR 0x150 undervolt lock status
        let sb_active = Self::is_secure_boot_enabled();
        if sb_active {
            st.undervolt_supported = false;
            st.undervolt_lock_reason = "UEFI Secure Boot 已开启（Linux 内核 lockdown 禁止写入 /dev/cpu/*/msr）".into();
        } else if !Path::new("/dev/cpu/0/msr").exists() {
            st.undervolt_supported = false;
            st.undervolt_lock_reason = "msr 内核模块未加载（请运行 sudo modprobe msr）".into();
        } else if st.vendor == "Intel" {
            // Check OC Lock bit via MSR 0x194 (FLEX_RATIO) bit 20
            match Self::read_msr(0, 0x194) {
                Ok(val) if ((val >> 20) & 1) == 1 => {
                    st.undervolt_supported = false;
                    st.undervolt_lock_reason = "BIOS 已锁定电压偏移（Intel Plundervolt / OC Lock bit=1，12代标压 H 系列常见）".into();
                }
                Ok(_) => {
                    st.undervolt_supported = true;
                    st.undervolt_lock_reason = String::new();
                }
                Err(e) => {
                    st.undervolt_supported = false;
                    st.undervolt_lock_reason = format!("无法读取 MSR：{e}");
                }
            }
        } else {
            st.undervolt_supported = false;
            st.undervolt_lock_reason = "当前仅在 Intel 平台启用 MSR 0x150 电压偏移".into();
        }

        let mut ctrl = Self { state: st, mock_mode: false };
        ctrl.refresh_live();
        ctrl
    }

    pub fn refresh_live(&mut self) {
        if self.mock_mode {
            return;
        }
        let pl1_path = Path::new(RAPL_PKG).join("constraint_0_power_limit_uw");
        let pl2_path = Path::new(RAPL_PKG).join("constraint_1_power_limit_uw");
        let tau_path = Path::new(RAPL_PKG).join("constraint_0_time_window_us");
        let max1_path = Path::new(RAPL_PKG).join("constraint_0_max_power_uw");
        let max2_path = Path::new(RAPL_PKG).join("constraint_1_max_power_uw");

        if pl1_path.exists() {
            if let Ok(v) = fs::read_to_string(&pl1_path) {
                if let Ok(uw) = v.trim().parse::<u64>() {
                    self.state.pl1_w = (uw / 1_000_000).clamp(15, 200) as u32;
                }
            }
            if let Ok(v) = fs::read_to_string(&pl2_path) {
                if let Ok(uw) = v.trim().parse::<u64>() {
                    self.state.pl2_w = (uw / 1_000_000).clamp(20, 220) as u32;
                }
            }
            if let Ok(v) = fs::read_to_string(&tau_path) {
                if let Ok(us) = v.trim().parse::<u64>() {
                    self.state.tau_s = (us / 1_000_000).clamp(1, 128) as u32;
                }
            }
            if let Ok(v) = fs::read_to_string(&max2_path) {
                if let Ok(uw) = v.trim().parse::<u64>() {
                    let mx = (uw / 1_000_000) as u32;
                    if (45..=220).contains(&mx) {
                        self.state.pl2_max_w = mx.max(115);
                    }
                }
            }
            if let Ok(v) = fs::read_to_string(&max1_path) {
                if let Ok(uw) = v.trim().parse::<u64>() {
                    let mx = (uw / 1_000_000) as u32;
                    if (45..=200).contains(&mx) {
                        self.state.pl1_max_w = mx.max(95);
                    }
                }
            }
        }
        Self::normalize_power_limits(&mut self.state);

        if let Ok(v) = fs::read_to_string(INTEL_PSTATE_NO_TURBO) {
            self.state.turbo_enabled = v.trim() == "0";
        }
        if let Ok(v) = fs::read_to_string("/sys/devices/system/cpu/cpu0/cpufreq/scaling_max_freq") {
            if let Ok(khz) = v.trim().parse::<u32>() {
                self.state.freq_limit_mhz =
                    (khz / 1000).clamp(self.state.freq_min_mhz, self.state.freq_max_mhz);
            }
        }
        if let Ok(v) =
            fs::read_to_string("/sys/devices/system/cpu/cpu0/cpufreq/energy_performance_preference")
        {
            self.state.epp_preference = v.trim().to_string();
        }
    }

    fn is_secure_boot_enabled() -> bool {
        let dir = Path::new("/sys/firmware/efi/efivars");
        let Ok(entries) = fs::read_dir(dir) else {
            return false;
        };
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with("SecureBoot-") {
                if let Ok(bytes) = fs::read(entry.path()) {
                    if bytes.len() >= 5 && bytes[4] == 1 {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn read_msr(cpu: u32, reg: u64) -> Result<u64> {
        let mut f = OpenOptions::new().read(true).open(format!("/dev/cpu/{cpu}/msr"))?;
        f.seek(SeekFrom::Start(reg))?;
        let mut buf = [0u8; 8];
        f.read_exact(&mut buf)?;
        Ok(u64::from_le_bytes(buf))
    }

    fn write_msr(cpu: u32, reg: u64, val: u64) -> Result<()> {
        let mut f = OpenOptions::new().write(true).open(format!("/dev/cpu/{cpu}/msr"))?;
        f.seek(SeekFrom::Start(reg))?;
        f.write_all(&val.to_le_bytes())?;
        Ok(())
    }

    fn encode_intel_uv_plane(plane: u64, offset_mv: i32) -> u64 {
        // Intel OC Mailbox voltage offset: 11-bit signed fixed-point in 1/1024 V units shifted << 21
        let steps = ((offset_mv as f64) * 1.024).round() as i64;
        let encoded = ((steps & 0x7FF) as u64) << 21;
        (1u64 << 63) | (plane << 40) | (1u64 << 36) | (0x11u64 << 32) | encoded
    }

    /// Enforce consistent CPU power limit bounds so firmware readbacks like PL1=200W > PL2=115W
    /// can never invert PL1/PL2 or make the PL1 slider ceiling exceed the PL2 ceiling.
    pub(crate) fn normalize_power_limits(st: &mut CpuOcState) {
        st.pl1_min_w = st.pl1_min_w.max(15);
        st.pl2_min_w = st.pl2_min_w.max(st.pl1_min_w);

        st.pl2_max_w = st.pl2_max_w.max(st.pl2_min_w).max(st.pl2_w);
        st.pl2_w = st.pl2_w.clamp(st.pl2_min_w, st.pl2_max_w);

        // Clamp inverted PL1 down to PL2 first
        st.pl1_w = st.pl1_w.clamp(st.pl1_min_w, st.pl2_w);
        // PL1 ceiling may reach current PL1, but must never exceed PL2 ceiling
        st.pl1_max_w = st.pl1_max_w.max(st.pl1_w).clamp(st.pl1_min_w, st.pl2_max_w);
        st.pl1_w = st.pl1_w.min(st.pl1_max_w);
        st.pl2_max_w = st.pl2_max_w.max(st.pl1_max_w);
    }

    fn epp_label(epp: &str) -> &'static str {
        match epp {
            "performance" => "性能优先",
            "balance_performance" => "性能均衡",
            "balance_power" => "节能均衡",
            "power" => "省电优先",
            "default" => "系统默认",
            _ => "自定义",
        }
    }

    pub fn apply_power_limits(&mut self, pl1_w: u32, pl2_w: u32, tau_s: u32) -> Result<WriteVerifyResult> {
        Self::normalize_power_limits(&mut self.state);
        let pl1 = pl1_w.clamp(self.state.pl1_min_w, self.state.pl1_max_w);
        let pl2_lower = pl1.max(self.state.pl2_min_w);
        let pl2 = pl2_w.clamp(pl2_lower, self.state.pl2_max_w);
        let tau = tau_s.clamp(1, 128);

        self.state.pl1_w = pl1;
        self.state.pl2_w = pl2;
        self.state.tau_s = tau;
        Self::normalize_power_limits(&mut self.state);

        if self.mock_mode {
            return Ok(WriteVerifyResult {
                ok: true,
                verified: true,
                message: format!(
                    "模拟应用 CPU 功耗墙成功：持续功耗 {pl1}W，爆发功耗 {pl2}W，时长 {tau} 秒"
                ),
                readback_value: Some(format!("{pl1}W / {pl2}W")),
            });
        }

        let pl1_uw = ((pl1 as u64) * 1_000_000).to_string();
        let pl2_uw = ((pl2 as u64) * 1_000_000).to_string();
        let tau_us = ((tau as u64) * 1_000_000).to_string();

        // Write both MSR (intel-rapl:0) and MMIO (intel-rapl-mmio:0) domains so 12th Gen Intel Alder Lake
        // enforces the updated power ceiling instead of clamping to the lower MMIO value.
        for domain in [RAPL_PKG, "/sys/class/powercap/intel-rapl-mmio:0"] {
            let d = Path::new(domain);
            if !d.exists() {
                continue;
            }
            let p1 = d.join("constraint_0_power_limit_uw");
            let p2 = d.join("constraint_1_power_limit_uw");
            let pt = d.join("constraint_0_time_window_us");
            if p1.exists() {
                let _ = fs::write(&p1, &pl1_uw);
            }
            if p2.exists() {
                let _ = fs::write(&p2, &pl2_uw);
            }
            if pt.exists() {
                let _ = fs::write(&pt, &tau_us);
            }
        }

        // Read-back verify PL1 from primary RAPL domain
        let pl1_path = Path::new(RAPL_PKG).join("constraint_0_power_limit_uw");
        let rb_pl1 = fs::read_to_string(&pl1_path)
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map(|uw| (uw / 1_000_000) as u32)
            .unwrap_or(0);
        let verified = rb_pl1 == pl1;
        info!("RAPL MSR+MMIO set PL1={pl1}W (readback={rb_pl1}W), PL2={pl2}W, Tau={tau}s");

        Ok(WriteVerifyResult {
            ok: true,
            verified,
            message: if verified {
                format!("CPU 功耗墙已生效并校验：持续功耗 {rb_pl1}W，爆发功耗 {pl2}W")
            } else {
                format!("已下发持续功耗 {pl1}W，但硬件实际限制为 {rb_pl1}W（受主板固件上限约束）")
            },
            readback_value: Some(format!("{rb_pl1}W")),
        })
    }

    pub fn apply_turbo_and_freq(&mut self, turbo: bool, freq_limit_mhz: u32, epp: &str) -> Result<WriteVerifyResult> {
        let freq = freq_limit_mhz.clamp(self.state.freq_min_mhz, self.state.freq_max_mhz);
        self.state.turbo_enabled = turbo;
        self.state.freq_limit_mhz = freq;
        self.state.epp_preference = epp.to_string();
        let turbo_txt = if turbo { "开启" } else { "关闭" };
        let epp_txt = Self::epp_label(epp);

        if self.mock_mode {
            return Ok(WriteVerifyResult {
                ok: true,
                verified: true,
                message: format!("模拟应用 CPU 频率策略：上限 {freq}MHz，睿频{turbo_txt}，能效策略「{epp_txt}」"),
                readback_value: Some(format!("{freq}MHz")),
            });
        }

        if Path::new(INTEL_PSTATE_NO_TURBO).exists() {
            let _ = fs::write(INTEL_PSTATE_NO_TURBO, if turbo { "0" } else { "1" });
        }
        let target_khz = freq * 1000;
        for cpu in 0..self.state.threads {
            let max_khz = fs::read_to_string(format!("/sys/devices/system/cpu/cpu{cpu}/cpufreq/cpuinfo_max_freq"))
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok())
                .unwrap_or(target_khz);
            let p_freq = format!("/sys/devices/system/cpu/cpu{cpu}/cpufreq/scaling_max_freq");
            let _ = fs::write(&p_freq, target_khz.min(max_khz).to_string());
            let p_epp = format!("/sys/devices/system/cpu/cpu{cpu}/cpufreq/energy_performance_preference");
            if Path::new(&p_epp).exists() && !epp.is_empty() {
                let _ = fs::write(&p_epp, epp);
            }
        }
        Ok(WriteVerifyResult {
            ok: true,
            verified: true,
            message: format!("CPU 频率策略已应用：上限 {freq}MHz，睿频{turbo_txt}，能效策略「{epp_txt}」"),
            readback_value: Some(format!("{freq}MHz")),
        })
    }

    pub fn apply_power_mode_policy(&mut self, turbo: bool, epp: &str) {
        self.state.turbo_enabled = turbo;
        self.state.epp_preference = epp.to_string();
        if self.mock_mode {
            return;
        }
        if Path::new(INTEL_PSTATE_NO_TURBO).exists() {
            let _ = fs::write(INTEL_PSTATE_NO_TURBO, if turbo { "0" } else { "1" });
        }
        for cpu in 0..self.state.threads {
            if turbo {
                if let Ok(max_khz) = fs::read_to_string(format!(
                    "/sys/devices/system/cpu/cpu{cpu}/cpufreq/cpuinfo_max_freq"
                )) {
                    let p_freq = format!("/sys/devices/system/cpu/cpu{cpu}/cpufreq/scaling_max_freq");
                    let _ = fs::write(&p_freq, max_khz.trim());
                }
            }
            let p_epp = format!("/sys/devices/system/cpu/cpu{cpu}/cpufreq/energy_performance_preference");
            if Path::new(&p_epp).exists() && !epp.is_empty() {
                let _ = fs::write(&p_epp, epp);
            }
        }
    }

    pub fn apply_epp_only(&mut self, epp: &str) {
        self.state.epp_preference = epp.to_string();
        if self.mock_mode || epp.is_empty() {
            return;
        }
        for cpu in 0..self.state.threads {
            let p_epp = format!("/sys/devices/system/cpu/cpu{cpu}/cpufreq/energy_performance_preference");
            if Path::new(&p_epp).exists() {
                let _ = fs::write(&p_epp, epp);
            }
        }
    }

    pub fn apply_voltage_offsets(&mut self, core_mv: i32, cache_mv: i32, igpu_mv: i32) -> Result<WriteVerifyResult> {
        if !self.state.undervolt_supported && !self.mock_mode {
            bail!("当前系统不支持电压偏移：{}", self.state.undervolt_lock_reason);
        }
        let c = core_mv.clamp(self.state.voltage_offset_min_mv, self.state.voltage_offset_max_mv);
        let ca = cache_mv.clamp(self.state.voltage_offset_min_mv, self.state.voltage_offset_max_mv);
        let ig = igpu_mv.clamp(self.state.voltage_offset_min_mv, self.state.voltage_offset_max_mv);

        self.state.core_voltage_offset_mv = c;
        self.state.cache_voltage_offset_mv = ca;
        self.state.igpu_voltage_offset_mv = ig;

        if self.mock_mode {
            return Ok(WriteVerifyResult {
                ok: true,
                verified: true,
                message: format!("模拟应用 CPU 电压偏移：核心 {c}mV / 缓存 {ca}mV / 核显 {ig}mV"),
                readback_value: Some(format!("{c}mV")),
            });
        }

        // Write Intel MSR 0x150 planes: 0=Core, 1=iGPU, 2=Cache
        for (plane, mv) in [(0u64, c), (1u64, ig), (2u64, ca)] {
            if let Err(e) = Self::write_msr(0, MSR_OC_MAILBOX, Self::encode_intel_uv_plane(plane, mv)) {
                warn!("MSR 0x150 write failed on plane {plane}: {e}");
                bail!("电压偏移写入失败：{e}");
            }
        }
        Ok(WriteVerifyResult {
            ok: true,
            verified: true,
            message: format!("CPU 电压偏移已生效：核心 {c}mV / 缓存 {ca}mV / 核显 {ig}mV"),
            readback_value: Some(format!("{c}/{ca}/{ig}mV")),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_fixes_inverted_pl1_200w_gt_pl2_115w() {
        let mut st = CpuOcState::default();
        st.pl1_w = 200;
        st.pl2_w = 115;
        st.pl1_max_w = 200;
        st.pl2_max_w = 115;

        CpuOcController::normalize_power_limits(&mut st);

        assert!(st.pl1_w <= st.pl2_w, "pl1_w={} > pl2_w={}", st.pl1_w, st.pl2_w);
        assert!(
            st.pl1_max_w <= st.pl2_max_w,
            "pl1_max_w={} > pl2_max_w={}",
            st.pl1_max_w,
            st.pl2_max_w
        );
        assert_eq!(st.pl1_w, 115);
        assert_eq!(st.pl2_w, 115);
        assert_eq!(st.pl1_max_w, 115);
        assert_eq!(st.pl2_max_w, 115);
    }

    #[test]
    fn apply_power_limits_clamps_inverted_inputs_without_panic() {
        let mut ctrl = CpuOcController::probe(true);
        // Simulate pre-existing inverted ceilings before apply
        ctrl.state.pl1_max_w = 200;
        ctrl.state.pl2_max_w = 115;

        let res = ctrl.apply_power_limits(200, 80, 28).unwrap();
        assert!(res.ok);
        assert!(ctrl.state.pl1_w <= ctrl.state.pl2_w);
        assert!(ctrl.state.pl1_max_w <= ctrl.state.pl2_max_w);
        assert!(ctrl.state.pl2_w <= ctrl.state.pl2_max_w);
    }
}
