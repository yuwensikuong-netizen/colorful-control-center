//! Realistic Colorful X15 AT 2022 (Intel i5-12500H + NVIDIA RTX 3060 Laptop GPU)
//! hardware backend simulator used automatically when `/dev/colorful_clevo` is not present
//! (e.g. cloud development, CI tests, or desktop preview).

use crate::config::PersistedConfig;
use cc_protocol::dchu::*;
use cc_protocol::types::*;
use std::time::{SystemTime, UNIX_EPOCH};

pub struct MockHardware {
    pub power_mode: PowerMode,
    pub gpu_mux_mode: GpuMuxMode,
    pub fan_mode: FanMode,
    pub fan_offset: u8,
    pub curves: FanCurveSet,
    pub antidust_running: bool,
    pub antidust_ticks: u8,
    pub battery_ac_off: bool,
    pub battery_refresh_active: bool,
    pub charge_start: u8,
    pub charge_stop: u8,
    pub tick: u64,
}

impl Default for MockHardware {
    fn default() -> Self {
        Self {
            power_mode: PowerMode::Entertainment,
            gpu_mux_mode: GpuMuxMode::MsHybrid,
            fan_mode: FanMode::Auto,
            fan_offset: 0,
            curves: FanCurveSet::default(),
            antidust_running: false,
            antidust_ticks: 0,
            battery_ac_off: false,
            battery_refresh_active: false,
            charge_start: 70,
            charge_stop: 80,
            tick: 0,
        }
    }
}

impl MockHardware {
    pub fn capabilities(&self) -> HardwareCapabilities {
        HardwareCapabilities {
            backend_mode: "mock".into(),
            dmi_vendor: "COLORFUL".into(),
            dmi_product: "X15 AT 2022 (Simulated)".into(),
            dmi_board: "NP50PNJ / Clevo X15 AT".into(),
            dmi_bios_version: "1.07.09TCF1".into(),
            cpu_model: "12th Gen Intel(R) Core(TM) i5-12500H".into(),
            gpu_model: "NVIDIA GeForce RTX 3060 Laptop GPU".into(),
            fan_count: 2,
            support_custom_fan: true,
            support_maxq: true,
            support_fan_offset: true,
            support_antidust: true,
            support_mux_switch: true,
            keyboard_type: KeyboardHardwareType::WmiSingleZone,
            has_lightbar: false,
            has_logo_led: false,
            write_guard_active: false,
            write_guard_reason: String::new(),
            support_battery_refresh: true,
            supported_mux_modes: vec![
                GpuMuxMode::Integrated,
                GpuMuxMode::Discrete,
                GpuMuxMode::MsHybrid,
                GpuMuxMode::Dds,
            ],
            support_silent_fan: true,
            prime_profile: None,
        }
    }

    pub fn mock_battery_state(&self, cfg: &PersistedConfig) -> BatteryState {
        BatteryState {
            present: true,
            ac_online: !self.battery_ac_off,
            status: if self.battery_ac_off {
                "Discharging".into()
            } else {
                "Not charging".into()
            },
            capacity_pct: 80,
            health_pct: 94,
            design_capacity_mwh: 53_350,
            full_charge_capacity_mwh: 50_150,
            energy_now_mwh: 40_120,
            voltage_mv: 15_400,
            power_w: if self.battery_ac_off { 28.5 } else { 0.0 },
            cycle_count: 68,
            cycle_count_known: true,
            manufacture_date: Some("2022-08-12".into()),
            verdict: BatteryHealthVerdict::Healthy,
            charge_limit_enabled: cfg.battery_charge_limit_enabled,
            charge_mode: cfg.battery_charge_mode.clone(),
            charge_start_pct: cfg.battery_charge_start_pct,
            charge_stop_pct: cfg.battery_charge_stop_pct,
            valid_start_steps: vec![40, 50, 60, 70, 80, 95],
            valid_stop_steps: vec![60, 70, 80, 90, 100],
            refresh_stage: BatteryRefreshStage::Idle,
            refresh_elapsed_secs: 0,
            last_refresh_date: cfg.battery_last_refresh_date.clone(),
        }
    }

    pub fn sample_telemetry(&mut self) -> SystemTelemetry {
        self.tick = self.tick.wrapping_add(1);
        let wave = ((self.tick as f32 * 0.35).sin() * 3.5) as f32;

        if self.antidust_running {
            self.antidust_ticks = self.antidust_ticks.saturating_add(1);
            if self.antidust_ticks > 12 {
                self.antidust_running = false;
                self.antidust_ticks = 0;
            }
        }

        let (base_cpu_t, base_gpu_t, base_cpu_w, base_gpu_w, base_freq) = match self.power_mode {
            PowerMode::Quiet => (48.0, 42.0, 18.0, 10.0, 2400),
            PowerMode::PowerSaving => (44.0, 39.0, 12.0, 8.0, 1800),
            PowerMode::Entertainment => (58.0, 50.0, 34.0, 28.0, 3550),
            PowerMode::Performance => (71.0, 62.0, 54.0, 72.0, 4350),
        };

        let fan_cooling_delta = match self.fan_mode {
            FanMode::Max | FanMode::Turbo => -8.0,
            FanMode::Silent => 4.0,
            _ => 0.0,
        };

        let cpu_temp = (base_cpu_t + fan_cooling_delta + wave).clamp(32.0, 96.0);
        let gpu_temp = (base_gpu_t + fan_cooling_delta * 0.7 + wave * 0.6).clamp(30.0, 86.0);

        let eval_curve = |c: &FanCurve4, t: f32| -> u8 {
            if t <= c.t1 as f32 {
                c.d1
            } else if t <= c.t2 as f32 {
                let r = (t - c.t1 as f32) / ((c.t2 - c.t1).max(1) as f32);
                (c.d1 as f32 + r * (c.d2 - c.d1) as f32).round() as u8
            } else if t <= c.t3 as f32 {
                let r = (t - c.t2 as f32) / ((c.t3 - c.t2).max(1) as f32);
                (c.d2 as f32 + r * (c.d3 - c.d2) as f32).round() as u8
            } else {
                let r = ((t - c.t3 as f32) / ((c.t4 - c.t3).max(1) as f32)).min(1.0);
                (c.d3 as f32 + r * (c.d4 - c.d3) as f32).round() as u8
            }
        };

        let (cpu_duty, gpu_duty) = if self.antidust_running {
            (100, 100)
        } else {
            match self.fan_mode {
                FanMode::Max | FanMode::Turbo => (100, 100),
                FanMode::Silent => (28, 25),
                FanMode::MaxQ => (45, 42),
                FanMode::Custom => (
                    eval_curve(&self.curves.cpu, cpu_temp),
                    eval_curve(&self.curves.gpu1, gpu_temp),
                ),
                FanMode::Auto => {
                    let base = eval_curve(&FanCurve4::default(), cpu_temp);
                    let base_g = eval_curve(&FanCurveSet::default().gpu1, gpu_temp);
                    (
                        base.saturating_add(self.fan_offset / 3).min(100),
                        base_g.saturating_add(self.fan_offset / 3).min(100),
                    )
                }
            }
        };

        let cpu_rpm = (cpu_duty as u32) * 56;
        let gpu_rpm = (gpu_duty as u32) * 54;
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        SystemTelemetry {
            timestamp_ms: now_ms,
            cpu_temp_c: (cpu_temp * 10.0).round() / 10.0,
            cpu_ec_temp_c: cpu_temp.round() as u8,
            cpu_usage_pct: ((base_cpu_w / 65.0) * 100.0 + wave * 2.0).clamp(4.0, 99.0),
            cpu_freq_mhz: (base_freq as f32 + wave * 45.0).max(800.0) as u32,
            cpu_power_w: (base_cpu_w + wave * 0.9).max(5.0),
            gpu_temp_c: (gpu_temp * 10.0).round() / 10.0,
            gpu_ec_temp_c: gpu_temp.round() as u8,
            gpu_usage_pct: ((base_gpu_w / 115.0) * 100.0 + wave).clamp(2.0, 99.0),
            gpu_core_mhz: if base_gpu_w > 40.0 { 1680 } else { 420 },
            gpu_vram_mhz: if base_gpu_w > 40.0 { 7000 } else { 810 },
            gpu_power_w: (base_gpu_w + wave * 0.7).max(6.0),
            gpu_vram_used_mb: if base_gpu_w > 40.0 { 3420 } else { 640 },
            gpu_vram_total_mb: 6144,
            ram_used_mb: 6820,
            ram_total_mb: 16384,
            ram_usage_pct: 41.6,
            disk_read_mbs: 4.2,
            disk_write_mbs: 1.8,
            fan_cpu_rpm: cpu_rpm,
            fan_cpu_duty_pct: cpu_duty,
            fan_gpu1_rpm: gpu_rpm,
            fan_gpu1_duty_pct: gpu_duty,
            fan_gpu2_rpm: 0,
            fan_gpu2_duty_pct: 0,
            ac_online: !self.battery_ac_off,
            battery_pct: 80,
            total_system_power_w: base_cpu_w + base_gpu_w + 14.0,
        }
    }

    pub fn block13_curves_readback(&self) -> FanCurveSet {
        // Round-trip through real Block 14 encoder so even mock mode verifies byte math!
        let encoded = encode_block14_fan_table(&self.curves);
        let mut out = self.curves.clone();
        out.cpu.t2 = encoded[2];
        out.cpu.d2 = ((encoded[3] as f64 / 255.0) * 100.0).round() as u8;
        out.cpu.t3 = encoded[4];
        out.cpu.d3 = ((encoded[5] as f64 / 255.0) * 100.0).round() as u8;
        out.gpu1.t2 = encoded[6];
        out.gpu1.d2 = ((encoded[7] as f64 / 255.0) * 100.0).round() as u8;
        out.gpu1.t3 = encoded[8];
        out.gpu1.d3 = ((encoded[9] as f64 / 255.0) * 100.0).round() as u8;
        out
    }
}
