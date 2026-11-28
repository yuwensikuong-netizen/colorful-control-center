//! Module 8: CPU Power Limits (Intel RAPL PL1/PL2/Tau across both MSR and MMIO domains),
//! Turbo / Freq Limit / EPP, and Intel MSR 0x150 OC Mailbox Voltage Offset with automatic
//! BIOS/SecureBoot lock detection.

use anyhow::{bail, Result};
use cc_protocol::types::{CpuOcState, WriteVerifyResult};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use tracing::{info, warn};

const RAPL_PKG: &str = "/sys/class/powercap/intel-rapl:0";
const RAPL_MMIO: &str = "/sys/class/powercap/intel-rapl-mmio:0";
const INTEL_PSTATE_NO_TURBO: &str = "/sys/devices/system/cpu/intel_pstate/no_turbo";
const MSR_OC_MAILBOX: u64 = 0x150;

#[derive(Debug, Clone, Default)]
struct RaplDomainSnapshot {
    pl1_w: Option<u32>,
    pl2_w: Option<u32>,
    tau_s: Option<u32>,
    max1_w: Option<u32>,
    max2_w: Option<u32>,
}

fn read_u64_sysfs(path: &Path) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse::<u64>().ok()
}

fn read_rapl_domain(dir: &Path) -> Option<RaplDomainSnapshot> {
    if !dir.exists() {
        return None;
    }
    let pl1_w = read_u64_sysfs(&dir.join("constraint_0_power_limit_uw"))
        .map(|uw| (uw / 1_000_000).clamp(15, 250) as u32);
    let pl2_w = read_u64_sysfs(&dir.join("constraint_1_power_limit_uw"))
        .map(|uw| (uw / 1_000_000).clamp(15, 250) as u32);
    let tau_s = read_u64_sysfs(&dir.join("constraint_0_time_window_us"))
        .map(|us| (us / 1_000_000).clamp(1, 128) as u32);
    let max1_w = read_u64_sysfs(&dir.join("constraint_0_max_power_uw"))
        .map(|uw| (uw / 1_000_000) as u32)
        .filter(|&w| (15..=250).contains(&w));
    let max2_w = read_u64_sysfs(&dir.join("constraint_1_max_power_uw"))
        .map(|uw| (uw / 1_000_000) as u32)
        .filter(|&w| (20..=250).contains(&w));
    Some(RaplDomainSnapshot {
        pl1_w,
        pl2_w,
        tau_s,
        max1_w,
        max2_w,
    })
}

fn effective_opt_min(a: Option<u32>, b: Option<u32>) -> Option<u32> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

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

        // Probe Intel RAPL writability across both MMIO and MSR domains
        let is_writable = |dir: &str| {
            let p = Path::new(dir).join("constraint_0_power_limit_uw");
            p.exists() && OpenOptions::new().write(true).open(&p).is_ok()
        };
        st.rapl_writable = is_writable(RAPL_MMIO) || is_writable(RAPL_PKG);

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

    pub(crate) fn refresh_rapl_from_dirs(&mut self, mmio_dir: &Path, msr_dir: &Path) {
        let mmio = read_rapl_domain(mmio_dir);
        let msr = read_rapl_domain(msr_dir);
        if mmio.is_none() && msr.is_none() {
            Self::normalize_power_limits(&mut self.state);
            return;
        }

        // Effective limit on Intel Alder Lake+ is the tighter of MMIO and MSR constraints.
        if let Some(pl1) = effective_opt_min(
            mmio.as_ref().and_then(|s| s.pl1_w),
            msr.as_ref().and_then(|s| s.pl1_w),
        ) {
            self.state.pl1_w = pl1;
        }
        if let Some(pl2) = effective_opt_min(
            mmio.as_ref().and_then(|s| s.pl2_w),
            msr.as_ref().and_then(|s| s.pl2_w),
        ) {
            self.state.pl2_w = pl2;
        }
        // Prefer MMIO tau when present because MMIO governs the active SoC window.
        if let Some(tau) = mmio
            .as_ref()
            .and_then(|s| s.tau_s)
            .or_else(|| msr.as_ref().and_then(|s| s.tau_s))
        {
            self.state.tau_s = tau;
        }

        // Respect firmware max ceilings directly without artificially raising to 95W/115W.
        let fw_max1 = effective_opt_min(
            mmio.as_ref().and_then(|s| s.max1_w),
            msr.as_ref().and_then(|s| s.max1_w),
        );
        let fw_max2 = effective_opt_min(
            mmio.as_ref().and_then(|s| s.max2_w),
            msr.as_ref().and_then(|s| s.max2_w),
        );

        if let Some(m2) = fw_max2 {
            self.state.pl2_max_w = m2;
        } else {
            // Firmware reports 0 for constraint_1_max_power_uw: bind ceiling to current PL2
            self.state.pl2_max_w = self.state.pl2_w.max(self.state.pl2_min_w);
        }
        if let Some(m1) = fw_max1 {
            self.state.pl1_max_w = m1;
        } else {
            self.state.pl1_max_w = self.state.pl1_w.max(self.state.pl1_min_w);
        }

        Self::normalize_power_limits(&mut self.state);
    }

    pub fn refresh_live(&mut self) {
        if self.mock_mode {
            return;
        }
        self.refresh_rapl_from_dirs(Path::new(RAPL_MMIO), Path::new(RAPL_PKG));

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

    pub(crate) fn apply_power_limits_in_dirs(
        &mut self,
        mmio_dir: &Path,
        msr_dir: &Path,
        pl1_w: u32,
        pl2_w: u32,
        tau_s: u32,
    ) -> Result<WriteVerifyResult> {
        Self::normalize_power_limits(&mut self.state);
        let pl1 = pl1_w.clamp(self.state.pl1_min_w, self.state.pl1_max_w);
        let pl2_lower = pl1.max(self.state.pl2_min_w);
        let pl2 = pl2_w.clamp(pl2_lower, self.state.pl2_max_w);
        let tau = tau_s.clamp(1, 128);

        if self.mock_mode {
            self.state.pl1_w = pl1;
            self.state.pl2_w = pl2;
            self.state.tau_s = tau;
            Self::normalize_power_limits(&mut self.state);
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

        let existing: Vec<(&str, &Path)> = [("MMIO", mmio_dir), ("MSR", msr_dir)]
            .into_iter()
            .filter(|(_, d)| d.exists())
            .collect();

        if existing.is_empty() {
            bail!("未检测到 Intel RAPL 功耗控制节点（intel-rapl-mmio:0 / intel-rapl:0 均不存在）");
        }

        let mut write_errors: Vec<String> = Vec::new();
        let mut any_pl1_written = false;

        // Write both MMIO and MSR domains and explicitly record every error (never swallow with let _ =).
        for (label, d) in &existing {
            let p1 = d.join("constraint_0_power_limit_uw");
            let p2 = d.join("constraint_1_power_limit_uw");
            let pt = d.join("constraint_0_time_window_us");

            if p1.exists() {
                match fs::write(&p1, &pl1_uw) {
                    Ok(()) => any_pl1_written = true,
                    Err(e) => {
                        warn!("RAPL {label} PL1 write failed ({}): {e}", p1.display());
                        write_errors.push(format!("{label} PL1 写入失败：{e}"));
                    }
                }
            }
            if p2.exists() {
                if let Err(e) = fs::write(&p2, &pl2_uw) {
                    warn!("RAPL {label} PL2 write failed ({}): {e}", p2.display());
                    write_errors.push(format!("{label} PL2 写入失败：{e}"));
                }
            }
            if pt.exists() {
                if let Err(e) = fs::write(&pt, &tau_us) {
                    warn!("RAPL {label} Tau write failed ({}): {e}", pt.display());
                    write_errors.push(format!("{label} Tau 写入失败：{e}"));
                }
            }
        }

        if !any_pl1_written {
            bail!("CPU 功耗墙写入失败：{}", write_errors.join("；"));
        }

        // Read back BOTH MMIO and MSR domains to compute real effective limits & honest verified flag
        let mmio_rb = read_rapl_domain(mmio_dir);
        let msr_rb = read_rapl_domain(msr_dir);
        let eff_pl1 = effective_opt_min(
            mmio_rb.as_ref().and_then(|s| s.pl1_w),
            msr_rb.as_ref().and_then(|s| s.pl1_w),
        );
        let eff_pl2 = effective_opt_min(
            mmio_rb.as_ref().and_then(|s| s.pl2_w),
            msr_rb.as_ref().and_then(|s| s.pl2_w),
        );
        let eff_tau = mmio_rb
            .as_ref()
            .and_then(|s| s.tau_s)
            .or_else(|| msr_rb.as_ref().and_then(|s| s.tau_s));

        if let Some(v) = eff_pl1 {
            self.state.pl1_w = v;
        }
        if let Some(v) = eff_pl2 {
            self.state.pl2_w = v;
        }
        if let Some(v) = eff_tau {
            self.state.tau_s = v;
        }
        Self::normalize_power_limits(&mut self.state);

        let pl1_ok = eff_pl1 == Some(pl1);
        let pl2_ok = eff_pl2.map(|v| v == pl2).unwrap_or(false);
        let all_domains_pl1_ok = [&mmio_rb, &msr_rb]
            .into_iter()
            .flatten()
            .all(|s| s.pl1_w.map(|v| v == pl1).unwrap_or(true));
        let all_domains_pl2_ok = [&mmio_rb, &msr_rb]
            .into_iter()
            .flatten()
            .all(|s| s.pl2_w.map(|v| v == pl2).unwrap_or(true));

        let verified = write_errors.is_empty() && pl1_ok && pl2_ok && all_domains_pl1_ok && all_domains_pl2_ok;
        let rb_pl1 = eff_pl1.unwrap_or(0);
        let rb_pl2 = eff_pl2.unwrap_or(0);

        info!(
            "RAPL MMIO+MSR set PL1={pl1}W/PL2={pl2}W/Tau={tau}s -> effective readback PL1={rb_pl1}W/PL2={rb_pl2}W (verified={verified})"
        );

        let message = if verified {
            format!("CPU 功耗墙已生效并校验（MMIO+MSR 一致）：持续功耗 {rb_pl1}W，爆发功耗 {rb_pl2}W")
        } else if !write_errors.is_empty() {
            format!(
                "CPU 功耗墙部分写入失败（{}），当前有效读回：持续 {rb_pl1}W / 爆发 {rb_pl2}W",
                write_errors.join("；")
            )
        } else {
            format!(
                "已下发持续 {pl1}W / 爆发 {pl2}W，但硬件实际生效限制为持续 {rb_pl1}W / 爆发 {rb_pl2}W（受 MMIO/固件或 thermald 约束）"
            )
        };

        Ok(WriteVerifyResult {
            ok: write_errors.is_empty(),
            verified,
            message,
            readback_value: Some(format!("{rb_pl1}W / {rb_pl2}W")),
        })
    }

    pub fn apply_power_limits(&mut self, pl1_w: u32, pl2_w: u32, tau_s: u32) -> Result<WriteVerifyResult> {
        self.apply_power_limits_in_dirs(Path::new(RAPL_MMIO), Path::new(RAPL_PKG), pl1_w, pl2_w, tau_s)
    }

    pub fn apply_turbo_and_freq(&mut self, turbo: bool, freq_limit_mhz: u32, epp: &str) -> Result<WriteVerifyResult> {
        let freq = freq_limit_mhz.clamp(self.state.freq_min_mhz, self.state.freq_max_mhz);
        let turbo_txt = if turbo { "开启" } else { "关闭" };
        let epp_txt = Self::epp_label(epp);

        if self.mock_mode {
            self.state.turbo_enabled = turbo;
            self.state.freq_limit_mhz = freq;
            self.state.epp_preference = epp.to_string();
            return Ok(WriteVerifyResult {
                ok: true,
                verified: true,
                message: format!("模拟应用 CPU 频率策略：上限 {freq}MHz，睿频{turbo_txt}，能效策略「{epp_txt}」"),
                readback_value: Some(format!("{freq}MHz")),
            });
        }

        let mut errors: Vec<String> = Vec::new();
        let mut turbo_checked = false;
        let mut turbo_matched = true;
        if Path::new(INTEL_PSTATE_NO_TURBO).exists() {
            let want = if turbo { "0" } else { "1" };
            if let Err(e) = fs::write(INTEL_PSTATE_NO_TURBO, want) {
                warn!("Failed writing {INTEL_PSTATE_NO_TURBO}: {e}");
                errors.push(format!("睿频开关写入失败：{e}"));
                turbo_matched = false;
            } else {
                turbo_checked = true;
                turbo_matched = fs::read_to_string(INTEL_PSTATE_NO_TURBO)
                    .map(|s| s.trim() == want)
                    .unwrap_or(false);
            }
        }

        let target_khz = freq * 1000;
        let mut freq_write_ok = 0u32;
        let mut freq_write_fail = 0u32;
        let mut epp_write_ok = 0u32;
        let mut epp_write_fail = 0u32;

        for cpu in 0..self.state.threads {
            let max_khz = fs::read_to_string(format!("/sys/devices/system/cpu/cpu{cpu}/cpufreq/cpuinfo_max_freq"))
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok())
                .unwrap_or(target_khz);
            let p_freq = format!("/sys/devices/system/cpu/cpu{cpu}/cpufreq/scaling_max_freq");
            if Path::new(&p_freq).exists() {
                match fs::write(&p_freq, target_khz.min(max_khz).to_string()) {
                    Ok(()) => freq_write_ok += 1,
                    Err(e) => {
                        if freq_write_fail == 0 {
                            warn!("Failed writing {p_freq}: {e}");
                        }
                        freq_write_fail += 1;
                    }
                }
            }
            let p_epp = format!("/sys/devices/system/cpu/cpu{cpu}/cpufreq/energy_performance_preference");
            if Path::new(&p_epp).exists() && !epp.is_empty() {
                match fs::write(&p_epp, epp) {
                    Ok(()) => epp_write_ok += 1,
                    Err(e) => {
                        if epp_write_fail == 0 {
                            warn!("Failed writing {p_epp}: {e}");
                        }
                        epp_write_fail += 1;
                    }
                }
            }
        }

        if freq_write_fail > 0 {
            errors.push(format!("{freq_write_fail} 个逻辑核频率上限写入失败"));
        }
        if epp_write_fail > 0 {
            errors.push(format!("{epp_write_fail} 个逻辑核能效策略写入失败"));
        }

        // Read back actual live values from cpu0 so memory state stays truthful
        let rb_freq = fs::read_to_string("/sys/devices/system/cpu/cpu0/cpufreq/scaling_max_freq")
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .map(|khz| khz / 1000);
        let rb_epp = fs::read_to_string("/sys/devices/system/cpu/cpu0/cpufreq/energy_performance_preference")
            .ok()
            .map(|s| s.trim().to_string());
        let rb_turbo = fs::read_to_string(INTEL_PSTATE_NO_TURBO)
            .ok()
            .map(|s| s.trim() == "0");

        if let Some(t) = rb_turbo {
            self.state.turbo_enabled = t;
        } else if errors.is_empty() {
            self.state.turbo_enabled = turbo;
        }
        if let Some(f) = rb_freq {
            self.state.freq_limit_mhz = f.clamp(self.state.freq_min_mhz, self.state.freq_max_mhz);
        } else if freq_write_ok > 0 {
            self.state.freq_limit_mhz = freq;
        }
        if let Some(ref e) = rb_epp {
            self.state.epp_preference = e.clone();
        } else if epp_write_ok > 0 {
            self.state.epp_preference = epp.to_string();
        }

        let freq_matched = rb_freq.map(|f| f.abs_diff(freq) <= 50).unwrap_or(false);
        let epp_matched = if epp.is_empty() {
            true
        } else {
            rb_epp.as_deref() == Some(epp)
        };
        let verified = errors.is_empty()
            && (!turbo_checked || turbo_matched)
            && freq_write_ok > 0
            && freq_matched
            && epp_matched;

        let ok = errors.is_empty();
        let actual_freq = rb_freq.unwrap_or(self.state.freq_limit_mhz);
        let message = if verified {
            format!("CPU 频率策略已生效并校验：上限 {actual_freq}MHz，睿频{turbo_txt}，能效策略「{epp_txt}」")
        } else if !errors.is_empty() {
            format!("CPU 频率策略部分写入失败：{}", errors.join("；"))
        } else {
            format!("CPU 频率策略已下发，但读回与目标略有差异（当前上限 {actual_freq}MHz）")
        };

        Ok(WriteVerifyResult {
            ok,
            verified,
            message,
            readback_value: Some(format!("{actual_freq}MHz")),
        })
    }

    pub fn apply_power_mode_policy(&mut self, turbo: bool, epp: &str) -> bool {
        if self.mock_mode {
            self.state.turbo_enabled = turbo;
            self.state.epp_preference = epp.to_string();
            return true;
        }
        let mut all_ok = true;
        if Path::new(INTEL_PSTATE_NO_TURBO).exists() {
            let want = if turbo { "0" } else { "1" };
            if let Err(e) = fs::write(INTEL_PSTATE_NO_TURBO, want) {
                warn!("Power mode no_turbo write failed: {e}");
                all_ok = false;
            }
        }
        for cpu in 0..self.state.threads {
            let p_epp = format!("/sys/devices/system/cpu/cpu{cpu}/cpufreq/energy_performance_preference");
            if Path::new(&p_epp).exists() && !epp.is_empty() {
                if let Err(e) = fs::write(&p_epp, epp) {
                    warn!("Power mode EPP write failed on cpu{cpu}: {e}");
                    all_ok = false;
                }
            }
        }
        self.refresh_live();
        all_ok
    }

    pub fn apply_epp_only(&mut self, epp: &str) -> bool {
        if self.mock_mode {
            self.state.epp_preference = epp.to_string();
            return true;
        }
        if epp.is_empty() {
            return true;
        }
        let mut all_ok = true;
        let mut written = false;
        for cpu in 0..self.state.threads {
            let p_epp = format!("/sys/devices/system/cpu/cpu{cpu}/cpufreq/energy_performance_preference");
            if Path::new(&p_epp).exists() {
                match fs::write(&p_epp, epp) {
                    Ok(()) => written = true,
                    Err(e) => {
                        warn!("EPP write failed on cpu{cpu}: {e}");
                        all_ok = false;
                    }
                }
            }
        }
        self.refresh_live();
        all_ok && written && self.state.epp_preference == epp
    }

    pub fn apply_voltage_offsets(&mut self, core_mv: i32, cache_mv: i32, igpu_mv: i32) -> Result<WriteVerifyResult> {
        if !self.state.undervolt_supported && !self.mock_mode {
            bail!("当前系统不支持电压偏移：{}", self.state.undervolt_lock_reason);
        }
        let c = core_mv.clamp(self.state.voltage_offset_min_mv, self.state.voltage_offset_max_mv);
        let ca = cache_mv.clamp(self.state.voltage_offset_min_mv, self.state.voltage_offset_max_mv);
        let ig = igpu_mv.clamp(self.state.voltage_offset_min_mv, self.state.voltage_offset_max_mv);

        if self.mock_mode {
            self.state.core_voltage_offset_mv = c;
            self.state.cache_voltage_offset_mv = ca;
            self.state.igpu_voltage_offset_mv = ig;
            return Ok(WriteVerifyResult {
                ok: true,
                verified: true,
                message: format!("模拟应用 CPU 电压偏移：核心 {c}mV / 缓存 {ca}mV / 核显 {ig}mV"),
                readback_value: Some(format!("{c}mV")),
            });
        }

        // Write Intel MSR 0x150 planes: 0=Core, 1=iGPU, 2=Cache (only update state after write succeeds)
        for (plane, mv) in [(0u64, c), (1u64, ig), (2u64, ca)] {
            if let Err(e) = Self::write_msr(0, MSR_OC_MAILBOX, Self::encode_intel_uv_plane(plane, mv)) {
                warn!("MSR 0x150 write failed on plane {plane}: {e}");
                bail!("电压偏移写入失败：{e}");
            }
        }
        self.state.core_voltage_offset_mv = c;
        self.state.cache_voltage_offset_mv = ca;
        self.state.igpu_voltage_offset_mv = ig;
        Ok(WriteVerifyResult {
            ok: true,
            verified: false, // OC Mailbox write-only unless explicitly polled via read mailbox command
            message: format!("CPU 电压偏移已下发：核心 {c}mV / 缓存 {ca}mV / 核显 {ig}mV"),
            readback_value: Some(format!("{c}/{ca}/{ig}mV")),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_rapl_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cc-rapl-test-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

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
        ctrl.state.pl1_max_w = 200;
        ctrl.state.pl2_max_w = 115;

        let res = ctrl.apply_power_limits(200, 80, 28).unwrap();
        assert!(res.ok);
        assert!(ctrl.state.pl1_w <= ctrl.state.pl2_w);
        assert!(ctrl.state.pl1_max_w <= ctrl.state.pl2_max_w);
        assert!(ctrl.state.pl2_w <= ctrl.state.pl2_max_w);
    }

    #[test]
    fn refresh_rapl_respects_mmio_effective_limit_and_firmware_ceiling() {
        let mmio = make_temp_rapl_dir("mmio");
        let msr = make_temp_rapl_dir("msr");

        // Real X15 AT 22 layout: MMIO PL1=50W, MSR PL1=200W, max1=45W, PL2=115W, max2=0
        fs::write(mmio.join("constraint_0_power_limit_uw"), "50000000").unwrap();
        fs::write(mmio.join("constraint_1_power_limit_uw"), "115000000").unwrap();
        fs::write(mmio.join("constraint_0_max_power_uw"), "45000000").unwrap();
        fs::write(mmio.join("constraint_1_max_power_uw"), "0").unwrap();
        fs::write(mmio.join("constraint_0_time_window_us"), "28000000").unwrap();

        fs::write(msr.join("constraint_0_power_limit_uw"), "200000000").unwrap();
        fs::write(msr.join("constraint_1_power_limit_uw"), "115000000").unwrap();
        fs::write(msr.join("constraint_0_max_power_uw"), "45000000").unwrap();
        fs::write(msr.join("constraint_1_max_power_uw"), "0").unwrap();

        let mut ctrl = CpuOcController {
            state: CpuOcState::default(),
            mock_mode: false,
        };
        ctrl.refresh_rapl_from_dirs(&mmio, &msr);

        // Must reflect MMIO 50W (not 115W or 200W) and never artificially inflate pl1_max_w to 95W!
        assert_eq!(ctrl.state.pl1_w, 50);
        assert_eq!(ctrl.state.pl1_max_w, 50);
        assert_eq!(ctrl.state.pl2_w, 115);
        assert_eq!(ctrl.state.pl2_max_w, 115);

        // Apply 40W / 90W -> writes BOTH MMIO and MSR and verifies both
        let res = ctrl.apply_power_limits_in_dirs(&mmio, &msr, 40, 90, 28).unwrap();
        assert!(res.ok);
        assert!(res.verified);
        assert_eq!(fs::read_to_string(mmio.join("constraint_0_power_limit_uw")).unwrap(), "40000000");
        assert_eq!(fs::read_to_string(msr.join("constraint_0_power_limit_uw")).unwrap(), "40000000");
        assert_eq!(fs::read_to_string(mmio.join("constraint_1_power_limit_uw")).unwrap(), "90000000");

        let _ = fs::remove_dir_all(&mmio);
        let _ = fs::remove_dir_all(&msr);
    }
}
