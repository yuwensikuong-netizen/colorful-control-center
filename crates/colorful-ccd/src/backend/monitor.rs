//! Linux telemetry aggregator reading real `/proc` and `/sys` sensors
//! (CPU usage/freq/temp/RAPL power, RAM, disk I/O, battery, backlight) and merging with EC Block 12 & NVML.

use cc_protocol::types::{BatteryHealthVerdict, BatteryState, SystemTelemetry};
use std::fs;
use std::path::Path;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub struct LinuxMonitor {
    prev_cpu_idle: u64,
    prev_cpu_total: u64,
    prev_rapl_uj: Option<(u64, Instant)>,
    prev_disk: Option<(u64, u64, Instant)>,
}

impl Default for LinuxMonitor {
    fn default() -> Self {
        Self {
            prev_cpu_idle: 0,
            prev_cpu_total: 0,
            prev_rapl_uj: None,
            prev_disk: None,
        }
    }
}

impl LinuxMonitor {
    pub fn read_cpu_model() -> String {
        if let Ok(txt) = fs::read_to_string("/proc/cpuinfo") {
            for line in txt.lines() {
                if let Some(val) = line.strip_prefix("model name") {
                    if let Some((_, m)) = val.split_once(':') {
                        return m.trim().to_string();
                    }
                }
            }
        }
        "Unknown CPU".into()
    }

    pub fn read_dmi(field: &str) -> String {
        let path = format!("/sys/class/dmi/id/{field}");
        fs::read_to_string(path)
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    }

    pub fn read_cpu_usage_pct(&mut self) -> f32 {
        let Ok(txt) = fs::read_to_string("/proc/stat") else {
            return 0.0;
        };
        let Some(first) = txt.lines().next() else {
            return 0.0;
        };
        let nums: Vec<u64> = first
            .split_whitespace()
            .skip(1)
            .filter_map(|s| s.parse().ok())
            .collect();
        if nums.len() < 4 {
            return 0.0;
        }
        let idle = nums[3] + nums.get(4).copied().unwrap_or(0);
        let total: u64 = nums.iter().sum();

        let diff_idle = idle.saturating_sub(self.prev_cpu_idle);
        let diff_total = total.saturating_sub(self.prev_cpu_total);
        self.prev_cpu_idle = idle;
        self.prev_cpu_total = total;

        if diff_total == 0 {
            return 0.0;
        }
        (((diff_total - diff_idle) as f32 / diff_total as f32) * 100.0).clamp(0.0, 100.0)
    }

    pub fn read_cpu_freq_mhz() -> u32 {
        let mut sum_khz = 0u64;
        let mut cnt = 0u64;
        for cpu in 0..64 {
            let p = format!("/sys/devices/system/cpu/cpu{cpu}/cpufreq/scaling_cur_freq");
            if let Ok(s) = fs::read_to_string(&p) {
                if let Ok(v) = s.trim().parse::<u64>() {
                    sum_khz += v;
                    cnt += 1;
                }
            } else if cpu > 0 {
                break;
            }
        }
        if cnt > 0 {
            ((sum_khz / cnt) / 1000) as u32
        } else {
            0
        }
    }

    pub fn read_cpu_temp_c() -> f32 {
        // Prefer coretemp / k10temp hwmon Package id 0
        if let Ok(entries) = fs::read_dir("/sys/class/hwmon") {
            for entry in entries.flatten() {
                let path = entry.path();
                let name = fs::read_to_string(path.join("name"))
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                if name == "coretemp" || name == "k10temp" || name == "zenpower" {
                    if let Ok(s) = fs::read_to_string(path.join("temp1_input")) {
                        if let Ok(mc) = s.trim().parse::<f32>() {
                            return (mc / 1000.0 * 10.0).round() / 10.0;
                        }
                    }
                }
            }
        }
        // Fallback to thermal_zone0
        if let Ok(s) = fs::read_to_string("/sys/class/thermal/thermal_zone0/temp") {
            if let Ok(mc) = s.trim().parse::<f32>() {
                return (mc / 1000.0 * 10.0).round() / 10.0;
            }
        }
        0.0
    }

    pub fn read_cpu_rapl_power_w(&mut self) -> f32 {
        let p = "/sys/class/powercap/intel-rapl:0/energy_uj";
        let Ok(s) = fs::read_to_string(p) else {
            return 0.0;
        };
        let Ok(uj) = s.trim().parse::<u64>() else {
            return 0.0;
        };
        let now = Instant::now();
        let watts = if let Some((prev_uj, prev_t)) = self.prev_rapl_uj {
            let dt = now.duration_since(prev_t).as_secs_f32();
            if dt > 0.05 && uj >= prev_uj {
                ((uj - prev_uj) as f32 / 1_000_000.0) / dt
            } else {
                0.0
            }
        } else {
            0.0
        };
        self.prev_rapl_uj = Some((uj, now));
        (watts * 10.0).round() / 10.0
    }

    pub fn read_ram_mb() -> (u64, u64, f32) {
        let Ok(txt) = fs::read_to_string("/proc/meminfo") else {
            return (0, 0, 0.0);
        };
        let mut total_kb = 0u64;
        let mut avail_kb = 0u64;
        for line in txt.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                total_kb = rest.split_whitespace().next().and_then(|v| v.parse().ok()).unwrap_or(0);
            } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
                avail_kb = rest.split_whitespace().next().and_then(|v| v.parse().ok()).unwrap_or(0);
            }
        }
        let used_kb = total_kb.saturating_sub(avail_kb);
        let pct = if total_kb > 0 {
            (used_kb as f32 / total_kb as f32) * 100.0
        } else {
            0.0
        };
        (used_kb / 1024, total_kb / 1024, (pct * 10.0).round() / 10.0)
    }

    pub fn read_disk_mbs(&mut self) -> (f32, f32) {
        let Ok(txt) = fs::read_to_string("/proc/diskstats") else {
            return (0.0, 0.0);
        };
        let mut rd_sec = 0u64;
        let mut wr_sec = 0u64;
        for line in txt.lines() {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() >= 10 {
                let dev = cols[2];
                if (dev.starts_with("nvme") && dev.ends_with("n1"))
                    || (dev.starts_with("sd") && dev.len() == 3)
                {
                    rd_sec += cols[5].parse::<u64>().unwrap_or(0);
                    wr_sec += cols[9].parse::<u64>().unwrap_or(0);
                }
            }
        }
        let now = Instant::now();
        let res = if let Some((pr, pw, pt)) = self.prev_disk {
            let dt = now.duration_since(pt).as_secs_f32();
            if dt > 0.05 {
                let r = ((rd_sec.saturating_sub(pr) as f32) * 512.0 / 1_048_576.0) / dt;
                let w = ((wr_sec.saturating_sub(pw) as f32) * 512.0 / 1_048_576.0) / dt;
                ((r * 10.0).round() / 10.0, (w * 10.0).round() / 10.0)
            } else {
                (0.0, 0.0)
            }
        } else {
            (0.0, 0.0)
        };
        self.prev_disk = Some((rd_sec, wr_sec, now));
        res
    }

    pub fn read_battery_sysfs(base: &mut BatteryState) -> bool {
        let ps_dir = Path::new("/sys/class/power_supply");
        let Ok(entries) = fs::read_dir(ps_dir) else {
            return false;
        };

        let mut found_bat = false;
        for entry in entries.flatten() {
            let p = entry.path();
            let ty = fs::read_to_string(p.join("type")).unwrap_or_default();
            let ty = ty.trim();

            if ty == "Mains" {
                if let Ok(s) = fs::read_to_string(p.join("online")) {
                    base.ac_online = s.trim() == "1";
                }
            } else if ty == "Battery" {
                found_bat = true;
                base.present = true;
                let read_u32 = |name: &str| -> u32 {
                    fs::read_to_string(p.join(name))
                        .ok()
                        .and_then(|v| v.trim().parse::<u32>().ok())
                        .unwrap_or(0)
                };
                if let Ok(st) = fs::read_to_string(p.join("status")) {
                    base.status = st.trim().to_string();
                }
                base.capacity_pct = read_u32("capacity").min(100) as u8;
                let volt_uv = read_u32("voltage_now");
                base.voltage_mv = volt_uv / 1000;

                // Handle either energy_* (µWh) or charge_* (µAh)
                let design_uwh = read_u32("energy_full_design");
                let full_uwh = read_u32("energy_full");
                let now_uwh = read_u32("energy_now");
                if design_uwh > 0 {
                    base.design_capacity_mwh = design_uwh / 1000;
                    base.full_charge_capacity_mwh = full_uwh / 1000;
                    base.energy_now_mwh = now_uwh / 1000;
                } else {
                    let design_uah = read_u32("charge_full_design");
                    let full_uah = read_u32("charge_full");
                    let now_uah = read_u32("charge_now");
                    let v_nom = read_u32("voltage_min_design").max(volt_uv).max(11_400_000) as u64;
                    if design_uah > 0 {
                        base.design_capacity_mwh = ((design_uah as u64 * v_nom) / 1_000_000_000) as u32;
                        base.full_charge_capacity_mwh = ((full_uah as u64 * v_nom) / 1_000_000_000) as u32;
                        base.energy_now_mwh = ((now_uah as u64 * v_nom) / 1_000_000_000) as u32;
                    }
                }

                let power_uw = read_u32("power_now");
                if power_uw > 0 {
                    base.power_w = (power_uw as f32 / 1_000_000.0 * 10.0).round() / 10.0;
                } else {
                    let curr_ua = read_u32("current_now");
                    base.power_w = (((curr_ua as u64 * volt_uv as u64) as f64 / 1e12) * 10.0).round() as f32 / 10.0;
                }

                let cyc = read_u32("cycle_count");
                if cyc > 0 {
                    base.cycle_count = cyc;
                    base.cycle_count_known = true;
                }

                if base.design_capacity_mwh > 0 && base.full_charge_capacity_mwh > 0 {
                    let h = ((base.full_charge_capacity_mwh as f32 / base.design_capacity_mwh as f32) * 100.0)
                        .round()
                        .clamp(1.0, 100.0) as u8;
                    base.health_pct = h;
                    base.verdict = if h >= 80 {
                        BatteryHealthVerdict::Healthy
                    } else if h >= 60 {
                        BatteryHealthVerdict::Deteriorated
                    } else {
                        BatteryHealthVerdict::NeedReplacement
                    };
                }
            }
        }
        if !found_bat {
            base.present = false;
            base.verdict = BatteryHealthVerdict::NoBattery;
        }
        found_bat
    }

    pub fn read_backlight_pct() -> Option<u8> {
        let dir = Path::new("/sys/class/backlight");
        for entry in fs::read_dir(dir).ok()?.flatten() {
            let p = entry.path();
            let cur: f32 = fs::read_to_string(p.join("brightness")).ok()?.trim().parse().ok()?;
            let max: f32 = fs::read_to_string(p.join("max_brightness")).ok()?.trim().parse().ok()?;
            if max > 0.0 {
                return Some(((cur / max) * 100.0).round().clamp(1.0, 100.0) as u8);
            }
        }
        None
    }

    pub fn set_backlight_pct(pct: u8) -> bool {
        let dir = Path::new("/sys/class/backlight");
        let Ok(entries) = fs::read_dir(dir) else {
            return false;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if let Ok(max_s) = fs::read_to_string(p.join("max_brightness")) {
                if let Ok(max) = max_s.trim().parse::<f32>() {
                    let target = ((pct.clamp(1, 100) as f32 / 100.0) * max).round() as u32;
                    if fs::write(p.join("brightness"), target.to_string()).is_ok() {
                        return true;
                    }
                }
            }
        }
        false
    }

    pub fn build_real_telemetry(
        &mut self,
        ec_cpu_rpm: u32,
        ec_cpu_duty: u8,
        ec_cpu_temp: u8,
        ec_gpu1_rpm: u32,
        ec_gpu1_duty: u8,
        ec_gpu1_temp: u8,
        ec_gpu2_rpm: u32,
        ec_gpu2_duty: u8,
        gpu_temp: f32,
        gpu_usage: f32,
        gpu_core_mhz: u32,
        gpu_vram_mhz: u32,
        gpu_power_w: f32,
        gpu_vram_used_mb: u32,
        gpu_vram_total_mb: u32,
        ac_online: bool,
        battery_pct: u8,
    ) -> SystemTelemetry {
        let cpu_usage = self.read_cpu_usage_pct();
        let cpu_freq = Self::read_cpu_freq_mhz();
        let cpu_temp = {
            let t = Self::read_cpu_temp_c();
            if t > 0.0 { t } else { ec_cpu_temp as f32 }
        };
        let cpu_power = self.read_cpu_rapl_power_w();
        let (ram_used, ram_total, ram_pct) = Self::read_ram_mb();
        let (disk_r, disk_w) = self.read_disk_mbs();
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        SystemTelemetry {
            timestamp_ms: now_ms,
            cpu_temp_c: cpu_temp,
            cpu_ec_temp_c: ec_cpu_temp,
            cpu_usage_pct: (cpu_usage * 10.0).round() / 10.0,
            cpu_freq_mhz: cpu_freq,
            cpu_power_w: cpu_power,
            gpu_temp_c: if gpu_temp > 0.0 { gpu_temp } else { ec_gpu1_temp as f32 },
            gpu_ec_temp_c: ec_gpu1_temp,
            gpu_usage_pct: gpu_usage,
            gpu_core_mhz,
            gpu_vram_mhz,
            gpu_power_w,
            gpu_vram_used_mb,
            gpu_vram_total_mb,
            ram_used_mb: ram_used,
            ram_total_mb: ram_total,
            ram_usage_pct: ram_pct,
            disk_read_mbs: disk_r,
            disk_write_mbs: disk_w,
            fan_cpu_rpm: ec_cpu_rpm,
            fan_cpu_duty_pct: ec_cpu_duty,
            fan_gpu1_rpm: ec_gpu1_rpm,
            fan_gpu1_duty_pct: ec_gpu1_duty,
            fan_gpu2_rpm: ec_gpu2_rpm,
            fan_gpu2_duty_pct: ec_gpu2_duty,
            ac_online,
            battery_pct,
            total_system_power_w: ((cpu_power + gpu_power_w + 10.0) * 10.0).round() / 10.0,
        }
    }
}
