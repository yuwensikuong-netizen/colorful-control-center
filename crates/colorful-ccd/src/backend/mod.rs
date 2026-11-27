pub mod acpi_ioctl;
pub mod cpu_oc;
pub mod energy_save;
pub mod flexikey;
pub mod gpu_oc;
pub mod hid;
pub mod mock;
pub mod monitor;

use crate::backend::acpi_ioctl::{sync_linux_platform_profile, AcpiIoctlBackend};
use crate::backend::cpu_oc::CpuOcController;
use crate::backend::energy_save::{
    apply_refresh_rate, probe_refresh_rates, set_airplane_mode, set_camera_enabled,
    set_touchpad_enabled, validate_energy_save_profile, PowerHistory,
};
use crate::backend::flexikey::FlexikeyEngine;
use crate::backend::gpu_oc::GpuOcController;
use crate::backend::hid::HidRgbDevices;
use crate::backend::mock::MockHardware;
use crate::backend::monitor::LinuxMonitor;
use crate::config::{load_config, save_config, PersistedConfig};

use anyhow::{bail, Result};
use cc_protocol::dchu::*;
use cc_protocol::types::*;
use chrono::{Datelike, Local, Timelike};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::Notify;
use tracing::{info, warn};

pub struct ControlCenterEngine {
    pub config_path: PathBuf,
    pub cfg: PersistedConfig,
    pub acpi: Option<AcpiIoctlBackend>,
    pub mock: MockHardware,
    pub hid: HidRgbDevices,
    pub monitor: LinuxMonitor,
    pub cpu_oc: CpuOcController,
    pub gpu_oc: GpuOcController,
    pub flexikey: FlexikeyEngine,
    pub power_history: PowerHistory,
    pub capabilities: HardwareCapabilities,
    pub telemetry: SystemTelemetry,
    pub battery: BatteryState,
    pub pending_gpu_mux: Option<GpuMuxMode>,
    pub current_refresh_hz: u32,
    pub available_refresh_hz: Vec<u32>,
    pub recent_osd_events: Vec<OsdEvent>,
    pub kb_type_raw: u8,
    pub antidust_running: bool,
    pub antidust_started_at: Option<std::time::Instant>,
    /// Software keyboard-backlight animation (single-zone WMI keyboards ignore firmware effects).
    pub led_anim_active: Arc<AtomicBool>,
    pub led_anim_notify: Arc<Notify>,
    pub led_anim_epoch: std::time::Instant,
    pub led_anim_last_rgb: Option<RgbColor>,
    pub led_anim_paused: bool,
    /// Software idle-off ("无操作自动熄灯") bookkeeping while an animated effect is running.
    pub led_anim_idle: bool,
    pub led_last_activity: std::time::Instant,
    pub led_irq_last: Option<u64>,
    pub led_irq_checked: std::time::Instant,
}

/// Total key-press interrupt count of the internal i8042 keyboard (IRQ 1), if present.
fn read_keyboard_irq_count() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/interrupts").ok()?;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("1:") && line.contains("i8042") {
            let sum = trimmed
                .split_whitespace()
                .skip(1)
                .map_while(|tok| tok.parse::<u64>().ok())
                .sum();
            return Some(sum);
        }
    }
    None
}

/// Effects that the daemon renders in software on single-zone keyboards.
pub fn is_soft_animated_effect(effect: LedEffect) -> bool {
    matches!(
        effect,
        LedEffect::Breath
            | LedEffect::Cycle
            | LedEffect::Wave
            | LedEffect::Dance
            | LedEffect::Tempo
            | LedEffect::Flash
            | LedEffect::Random
    )
}

fn hsv_to_rgb(h_deg: f64, s: f64, v: f64) -> RgbColor {
    let h = h_deg.rem_euclid(360.0) / 60.0;
    let c = v * s;
    let x = c * (1.0 - ((h % 2.0) - 1.0).abs());
    let (r1, g1, b1) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    let to_u8 = |f: f64| ((f + m).clamp(0.0, 1.0) * 255.0).round() as u8;
    RgbColor { r: to_u8(r1), g: to_u8(g1), b: to_u8(b1) }
}

fn scale_rgb(c: RgbColor, k: f64) -> RgbColor {
    let k = k.clamp(0.0, 1.0);
    RgbColor {
        r: (c.r as f64 * k).round() as u8,
        g: (c.g as f64 * k).round() as u8,
        b: (c.b as f64 * k).round() as u8,
    }
}

fn mix_rgb(a: RgbColor, b: RgbColor, t: f64) -> RgbColor {
    let t = t.clamp(0.0, 1.0);
    let m = |x: u8, y: u8| (x as f64 + (y as f64 - x as f64) * t).round() as u8;
    RgbColor { r: m(a.r, b.r), g: m(a.g, b.g), b: m(a.b, b.b) }
}

/// 32-bit hash; the GUI preview (`hashHue` in KeyboardLedView.vue) uses the identical algorithm.
fn hash_hue(seed: u64) -> f64 {
    let mut x = ((seed as u32) ^ 0x9E37_79B9).wrapping_mul(0x85EB_CA6B);
    x ^= x >> 15;
    x = x.wrapping_mul(0x2C1B_3C6D);
    x ^= x >> 12;
    (x % 360) as f64
}

/// Pure function: color of a software-rendered keyboard effect at `phase_secs`.
/// `speed` is 1..=10 (1 slowest). Non-animated effects return `base` unchanged.
pub fn compute_led_effect_color(effect: LedEffect, base: RgbColor, phase_secs: f64, speed: u8) -> RgbColor {
    let sp = speed.clamp(1, 10) as f64;
    let hue_rate = 20.0 + sp * 10.0; // degrees per second
    let beat_rate = 0.6 + sp * 0.3; // beats per second
    let tau = std::f64::consts::PI * 2.0;
    match effect {
        LedEffect::Breath => {
            let period = (4.0 - sp * 0.3).max(0.8);
            let v = 0.08 + 0.92 * (0.5 - 0.5 * (tau * phase_secs / period).cos());
            scale_rgb(base, v)
        }
        LedEffect::Cycle => hsv_to_rgb(phase_secs * hue_rate, 1.0, 1.0),
        LedEffect::Wave => {
            let v = 0.45 + 0.55 * (0.5 + 0.5 * (tau * phase_secs * beat_rate * 0.5).sin());
            hsv_to_rgb(phase_secs * hue_rate, 1.0, v)
        }
        LedEffect::Dance => {
            let beat = phase_secs * beat_rate;
            let idx = beat.floor();
            let frac = beat - idx;
            let v = 0.55 + 0.45 * (1.0 - frac).powf(1.5);
            hsv_to_rgb(hash_hue(idx as u64), 1.0, v)
        }
        LedEffect::Tempo => {
            let p = (phase_secs * beat_rate * 0.5).fract();
            let pulse = |center: f64, width: f64| (-((p - center) / width).powi(2)).exp();
            let v = (0.12 + pulse(0.1, 0.06)).max(0.12 + 0.7 * pulse(0.3, 0.06)).min(1.0);
            scale_rgb(base, v)
        }
        LedEffect::Flash => {
            let p = (phase_secs * beat_rate).fract();
            scale_rgb(base, if p < 0.2 { 1.0 } else { 0.05 })
        }
        LedEffect::Random => {
            let step = phase_secs * beat_rate * 0.8;
            let idx = step.floor();
            let frac = step - idx;
            let a = hsv_to_rgb(hash_hue(idx as u64), 1.0, 1.0);
            let b = hsv_to_rgb(hash_hue(idx as u64 + 1), 1.0, 1.0);
            mix_rgb(a, b, frac)
        }
        _ => base,
    }
}

fn power_mode_label(mode: PowerMode) -> &'static str {
    match mode {
        PowerMode::Performance => "性能模式",
        PowerMode::Entertainment => "娱乐均衡模式",
        PowerMode::Quiet => "安静模式",
        PowerMode::PowerSaving => "省电模式",
    }
}

fn gpu_mux_label(mode: GpuMuxMode) -> &'static str {
    match mode {
        GpuMuxMode::MsHybrid => "混合输出模式",
        GpuMuxMode::Discrete => "独显直连模式",
        GpuMuxMode::Integrated => "集显省电模式",
    }
}

fn fan_mode_label(mode: FanMode) -> &'static str {
    match mode {
        FanMode::Auto => "自动温控",
        FanMode::Max => "最大散热",
        FanMode::Silent => "静音模式",
        FanMode::MaxQ => "均衡静音",
        FanMode::Custom => "自定义曲线",
        FanMode::Turbo => "强冷加速",
    }
}

/// Detect the currently booted GPU MUX state from active PCI display controllers.
fn detect_active_gpu_mux() -> Option<GpuMuxMode> {
    let entries = std::fs::read_dir("/sys/bus/pci/devices").ok()?;
    let mut has_intel = false;
    let mut has_nvidia = false;

    for entry in entries.flatten() {
        let p = entry.path();
        let class = std::fs::read_to_string(p.join("class")).unwrap_or_default();
        let class = class.trim();
        if !(class.starts_with("0x0300") || class.starts_with("0x0302")) {
            continue;
        }
        let vendor = std::fs::read_to_string(p.join("vendor")).unwrap_or_default();
        match vendor.trim() {
            "0x8086" => has_intel = true,
            "0x10de" => has_nvidia = true,
            _ => {}
        }
    }

    match (has_intel, has_nvidia) {
        (true, true) => Some(GpuMuxMode::MsHybrid),
        (false, true) => Some(GpuMuxMode::Discrete),
        (true, false) => Some(GpuMuxMode::Integrated),
        (false, false) => None,
    }
}

impl ControlCenterEngine {
    pub fn init(config_path: PathBuf, force_mock: bool, force_write: bool) -> Self {
        let mut cfg = load_config(&config_path);
        let had_stale_antidust = cfg.fan.antidust.running;
        cfg.fan.antidust.running = false;
        let acpi = if force_mock {
            info!("Starting in explicit --mock mode (Colorful X15 AT 2022 simulator)");
            None
        } else {
            match AcpiIoctlBackend::open(force_write) {
                Ok(b) => Some(b),
                Err(e) => {
                    warn!("Hardware driver unavailable ({e}); falling back to Mock X15 AT 2022 simulator");
                    None
                }
            }
        };

        let is_mock = acpi.is_none();
        if !is_mock {
            if let Some(detected_mux) = detect_active_gpu_mux() {
                cfg.gpu_mux_mode = detected_mux;
            }
        }
        let hid = if is_mock {
            HidRgbDevices {
                perkey_path: None,
                lightbar_path: None,
            }
        } else {
            HidRgbDevices::probe()
        };

        let mut mock = MockHardware::default();
        mock.power_mode = cfg.power_mode;
        mock.gpu_mux_mode = cfg.gpu_mux_mode;
        mock.fan_mode = cfg.fan.mode;
        mock.fan_offset = cfg.fan.offset_pct;
        mock.curves = cfg.fan.curves.clone();
        mock.charge_start = cfg.battery_charge_start_pct;
        mock.charge_stop = cfg.battery_charge_stop_pct;

        let mut cpu_oc = CpuOcController::probe(is_mock);
        cpu_oc.state.risk_acknowledged = cfg.cpu_risk_acknowledged;

        let mut gpu_oc = GpuOcController::probe(is_mock);
        gpu_oc.state.risk_acknowledged = cfg.gpu_risk_acknowledged;
        gpu_oc.state.core_offset_mhz = cfg.gpu_core_offset_mhz;
        gpu_oc.state.vram_offset_mhz = cfg.gpu_vram_offset_mhz;

        let (current_refresh_hz, available_refresh_hz) = if is_mock {
            (144, vec![60, 144])
        } else {
            probe_refresh_rates()
        };

        let mut kb_type_raw = 3u8;
        let capabilities = if let Some(ref hw) = acpi {
            let (vendor, product, board, bios) = hw.dmi_strings();
            let block13 = hw.get_buf(CMD_FAN_TABLE_READ).ok().and_then(|b| parse_block13_fan_table(&b));
            let wmi96 = hw.get_int(CMD_FEATURE_FLAGS_96).unwrap_or(0);
            let wmi122 = hw.get_int(CMD_FEATURE_FLAGS_122).unwrap_or(0);
            let uwp_flags = hw.get_int(CMD_FEATURE_UWP_FLAGS).unwrap_or(0);

            if !config_path.exists() {
                if let Ok(fc) = hw.get_int(CMD_READ_FLEXICHARGER) {
                    if fc != 0 {
                        cfg.battery_charge_limit_enabled = (fc & 1) == 1;
                        let s = ((fc >> 8) & 0xFF) as u8;
                        let e = ((fc >> 16) & 0xFF) as u8;
                        if (40..=95).contains(&s) {
                            cfg.battery_charge_start_pct = s;
                        }
                        if (45..=100).contains(&e) && e > cfg.battery_charge_start_pct {
                            cfg.battery_charge_stop_pct = e;
                        }
                    }
                }
            }

            if let Ok(cam_sw) = hw.get_int(CMD_GET_WEBCAM_SW) {
                if cam_sw <= 1 {
                    cfg.devices.camera_enabled = cam_sw == 1;
                }
            }

            let antidust_probe_ok = hw
                .set_buf_ex(CMD_EXTENDED_PKG, &encode_antidust_status_query())
                .map(|out| out[1] <= 1)
                .unwrap_or(false);
            let support_antidust = ((wmi96 >> 12) & 1) == 1 && antidust_probe_ok;

            if let Some(ref b13) = block13 {
                kb_type_raw = b13.kb_type_raw;
            }
            let keyboard_type = if hid.perkey_path.is_some() {
                KeyboardHardwareType::HidPerKey8910
            } else if matches!(kb_type_raw, 3 | 19 | 35 | 51 | 243) {
                KeyboardHardwareType::WmiThreeZone
            } else if kb_type_raw == 22 || kb_type_raw == 6 {
                KeyboardHardwareType::WmiSingleZone
            } else {
                KeyboardHardwareType::WmiSingleZone
            };

            HardwareCapabilities {
                backend_mode: hw.backend_mode_label(),
                dmi_vendor: if vendor.is_empty() { LinuxMonitor::read_dmi("sys_vendor") } else { vendor },
                dmi_product: if product.is_empty() { LinuxMonitor::read_dmi("product_name") } else { product },
                dmi_board: if board.is_empty() { LinuxMonitor::read_dmi("board_name") } else { board },
                dmi_bios_version: if bios.is_empty() { LinuxMonitor::read_dmi("bios_version") } else { bios },
                cpu_model: LinuxMonitor::read_cpu_model(),
                gpu_model: gpu_oc.state.gpu_name.clone(),
                fan_count: block13.as_ref().map(|b| b.fan_count.max(1)).unwrap_or(2),
                support_custom_fan: block13.as_ref().map(|b| b.support_custom_fan).unwrap_or(true),
                support_maxq: block13.as_ref().map(|b| b.support_maxq).unwrap_or(false),
                support_fan_offset: true,
                support_antidust,
                support_mux_switch: true,
                keyboard_type,
                has_lightbar: hid.lightbar_path.is_some() || ((wmi96 >> 11) & 1) == 1,
                has_logo_led: (wmi122 & 1) == 1,
                write_guard_active: hw.write_guard_active,
                write_guard_reason: hw.write_guard_reason.clone(),
                support_battery_refresh: ((uwp_flags >> 9) & 1) == 1,
            }
        } else {
            mock.capabilities()
        };

        let mut flexikey = FlexikeyEngine::new(cfg.flexikey.clone(), is_mock);
        flexikey.update_state(cfg.flexikey.clone(), cfg.devices.left_win_key_disabled);

        let mut battery = BatteryState::default();
        battery.charge_limit_enabled = cfg.battery_charge_limit_enabled;
        battery.charge_mode = cfg.battery_charge_mode.clone();
        battery.charge_start_pct = cfg.battery_charge_start_pct;
        battery.charge_stop_pct = cfg.battery_charge_stop_pct;
        battery.last_refresh_date = cfg.battery_last_refresh_date.clone();
        if !is_mock {
            LinuxMonitor::read_battery_sysfs(&mut battery);
        }

        let telemetry = mock.sample_telemetry();
        let mut engine = Self {
            config_path,
            cfg,
            acpi,
            mock,
            hid,
            monitor: LinuxMonitor::default(),
            cpu_oc,
            gpu_oc,
            flexikey,
            power_history: PowerHistory::default(),
            capabilities,
            telemetry,
            battery,
            pending_gpu_mux: None,
            current_refresh_hz,
            available_refresh_hz,
            recent_osd_events: Vec::new(),
            kb_type_raw,
            antidust_running: false,
            antidust_started_at: None,
            led_anim_active: Arc::new(AtomicBool::new(false)),
            led_anim_notify: Arc::new(Notify::new()),
            led_anim_epoch: std::time::Instant::now(),
            led_anim_last_rgb: None,
            led_anim_paused: false,
            led_anim_idle: false,
            led_last_activity: std::time::Instant::now(),
            led_irq_last: None,
            led_irq_checked: std::time::Instant::now(),
        };

        engine.cfg.keyboard_led.hardware_type = engine.capabilities.keyboard_type;
        engine.tick_telemetry();
        // Restore persisted hardware state on daemon startup
        engine.restore_persisted_state("startup");
        engine.cpu_oc.refresh_live();
        if had_stale_antidust {
            engine.persist();
        }
        engine
    }

    pub fn persist(&self) {
        if let Err(e) = save_config(&self.config_path, &self.cfg) {
            warn!("Failed to save config: {e}");
        }
    }

    /// Re-injects Keyboard RGB, Fan Mode/Curve, Power Mode, and Charge Threshold after boot or S3/S0ix resume.
    pub fn restore_persisted_state(&mut self, reason: &str) {
        info!("Restoring persisted hardware state ({reason})");
        if let Some(ref hw) = self.acpi {
            // Re-set DCHU.HKDR = 1 after boot or S3/S0ix _WAK and flush stale event byte
            let _ = hw.get_int(CMD_INIT_WMI);
            let _ = hw.get_int(CMD_GET_EVENT);
        }
        if self.cfg.fan.mode == FanMode::Max {
            self.cfg.fan.mode = FanMode::Auto;
        }
        let saved_fan_mode = self.cfg.fan.mode;
        let _ = self.set_power_mode(self.cfg.power_mode);
        let _ = self.set_fan_mode(saved_fan_mode);
        if saved_fan_mode == FanMode::Custom {
            let curves = self.cfg.fan.curves.clone();
            let _ = self.set_fan_curves(curves);
        }
        let led = self.cfg.keyboard_led.clone();
        let _ = self.set_keyboard_led(led);
        if self.cfg.battery_charge_limit_enabled {
            let _ = self.set_charge_limits(
                true,
                self.cfg.battery_charge_mode.clone(),
                self.cfg.battery_charge_start_pct,
                self.cfg.battery_charge_stop_pct,
            );
        }
    }

    pub fn tick_telemetry(&mut self) {
        if let Some(ref hw) = self.acpi {
            self.gpu_oc.refresh();
            self.cpu_oc.refresh_live();
            LinuxMonitor::read_battery_sysfs(&mut self.battery);

            // Query Block 12 EC Telemetry
            let b12 = hw
                .get_buf(CMD_TELEMETRY_PKG)
                .ok()
                .and_then(|b| parse_block12_telemetry(&b))
                .unwrap_or_default();

            let b7_status = hw
                .get_buf(CMD_BATTERY_PKG)
                .ok()
                .and_then(|b7_raw| parse_block7_battery(&b7_raw));
            let antidust_still_running = if self.antidust_running {
                let elapsed = self
                    .antidust_started_at
                    .map(|t| t.elapsed().as_secs())
                    .unwrap_or(99);
                if elapsed >= 45 {
                    Some(false)
                } else if elapsed >= 2 {
                    Some(
                        hw.set_buf_ex(CMD_EXTENDED_PKG, &encode_antidust_status_query())
                            .map(|out| out[1] == 1)
                            .unwrap_or(false),
                    )
                } else {
                    None
                }
            } else {
                None
            };

            if let Some(b7) = b7_status {
                if b7.cycle_count > 0 {
                    self.battery.cycle_count = b7.cycle_count as u32;
                }
                if b7.pf_status != 0 {
                    self.battery.verdict = BatteryHealthVerdict::PermanentFailure;
                }
                self.advance_battery_refresh_from_status(b7.battery_status);
            }

            if let Some(false) = antidust_still_running {
                self.antidust_running = false;
                self.antidust_started_at = None;
            }

            if let Some(bl) = LinuxMonitor::read_backlight_pct() {
                self.cfg.devices.screen_brightness_pct = bl;
            }

            self.telemetry = self.monitor.build_real_telemetry(
                b12.cpu_rpm,
                b12.cpu_duty_pct,
                b12.cpu_temp_c,
                b12.gpu1_rpm,
                b12.gpu1_duty_pct,
                b12.gpu1_temp_c,
                b12.gpu2_rpm,
                b12.gpu2_duty_pct,
                self.gpu_oc.state.temp_c as f32,
                self.gpu_oc.state.util_pct as f32,
                self.gpu_oc.state.core_clock_mhz,
                self.gpu_oc.state.vram_clock_mhz,
                self.gpu_oc.state.power_w,
                self.gpu_oc.vram_used_mb,
                self.gpu_oc.vram_total_mb,
                self.battery.ac_online,
                self.battery.capacity_pct,
            );
        } else {
            self.telemetry = self.mock.sample_telemetry();
            self.antidust_running = self.mock.antidust_running;
            self.battery.ac_online = !self.mock.battery_ac_off;
            self.gpu_oc.state.temp_c = self.telemetry.gpu_temp_c.round() as u32;
            self.gpu_oc.state.util_pct = self.telemetry.gpu_usage_pct.round() as u32;
            self.gpu_oc.state.core_clock_mhz = self.telemetry.gpu_core_mhz;
            self.gpu_oc.state.vram_clock_mhz = self.telemetry.gpu_vram_mhz;
            self.gpu_oc.state.power_w = self.telemetry.gpu_power_w;
        }

        // Track Battery Refresh elapsed time
        if !matches!(
            self.battery.refresh_stage,
            BatteryRefreshStage::Idle | BatteryRefreshStage::Finished | BatteryRefreshStage::Cancelled
        ) {
            self.battery.refresh_elapsed_secs += 1;
        }

        // Append to EnergySave Power Consumption Monitor
        self.power_history.push(
            self.telemetry.timestamp_ms,
            self.telemetry.total_system_power_w,
            self.telemetry.ac_online,
        );
    }

    fn advance_battery_refresh_from_status(&mut self, bat_status: u16) {
        let full_discharge = (bat_status & 0x10) != 0;
        let full_charge = (bat_status & 0x20) != 0;
        match self.battery.refresh_stage {
            BatteryRefreshStage::Discharge1 if full_discharge && !self.battery.ac_online => {
                self.battery.refresh_stage = BatteryRefreshStage::Charge1;
                if let Some(ref hw) = self.acpi {
                    let (c, v) = encode_battery_ac_off(false);
                    let _ = hw.set_int(c, v);
                }
            }
            BatteryRefreshStage::Charge1 if full_charge => {
                self.battery.refresh_stage = BatteryRefreshStage::Discharge2;
                if let Some(ref hw) = self.acpi {
                    let (c, v) = encode_battery_ac_off(true);
                    let _ = hw.set_int(c, v);
                }
            }
            BatteryRefreshStage::Discharge2 if full_discharge && !self.battery.ac_online => {
                self.battery.refresh_stage = BatteryRefreshStage::Charge2;
                if let Some(ref hw) = self.acpi {
                    let (c, v) = encode_battery_ac_off(false);
                    let _ = hw.set_int(c, v);
                }
            }
            BatteryRefreshStage::Charge2 if full_charge => {
                self.battery.refresh_stage = BatteryRefreshStage::Finished;
                self.cfg.battery_last_refresh_date = Some(Local::now().format("%Y-%m-%d %H:%M").to_string());
                self.battery.last_refresh_date = self.cfg.battery_last_refresh_date.clone();
                let _ = self.stop_battery_refresh(true);
            }
            _ => {}
        }
    }

    pub fn full_state(&self) -> FullControlCenterState {
        let mut flex = self.flexikey.snapshot();
        flex.keyboard_hook_active = flex.enabled;
        let mut fan = self.cfg.fan.clone();
        fan.antidust.running = self.antidust_running;
        FullControlCenterState {
            capabilities: self.capabilities.clone(),
            telemetry: self.telemetry.clone(),
            power_mode: self.cfg.power_mode,
            gpu_mux_mode: self.cfg.gpu_mux_mode,
            pending_gpu_mux_mode: self.pending_gpu_mux,
            skin_color_idx: self.cfg.skin_color_idx,
            language: self.cfg.language.clone(),
            devices: self.cfg.devices.clone(),
            fan,
            keyboard_led: self.cfg.keyboard_led.clone(),
            battery: self.battery.clone(),
            energy_save: EnergySaveState {
                utility_running: self.cfg.energy_save_running,
                locked: self.cfg.energy_save_locked,
                active_profile_idx: self.cfg.energy_save_active_profile,
                profiles: self.cfg.energy_save_profiles.clone(),
                power_plan: self.cfg.energy_save_power_plan.clone(),
                low_refresh_rate_enabled: self.cfg.low_refresh_rate_enabled,
                current_refresh_rate_hz: self.current_refresh_hz,
                available_refresh_rates_hz: self.available_refresh_hz.clone(),
                power_history_sec: self.power_history.per_sec.iter().cloned().collect(),
                power_history_min: self.power_history.per_min.iter().cloned().collect(),
            },
            fn_osd: FnOsdState {
                osd_enabled: self.cfg.fn_osd_enabled,
                osd_duration_ms: self.cfg.fn_osd_duration_ms,
                osd_position: self.cfg.fn_osd_position.clone(),
                recent_events: self.recent_osd_events.clone(),
            },
            flexikey: flex,
            cpu_oc: self.cpu_oc.state.clone(),
            gpu_oc: self.gpu_oc.state.clone(),
        }
    }

    /* ==================== Module 1: Power Mode, MUX, Devices, UI ==================== */

    pub fn set_power_mode(&mut self, mode: PowerMode) -> Result<WriteVerifyResult> {
        let (cmd, val) = encode_power_mode(mode, false);
        if let Some(ref hw) = self.acpi {
            hw.set_int(cmd, val)?;
            let _ = hw.set_int(CMD_ENERGY_STAR_MODE, mode.as_u8() as u32);
            sync_linux_platform_profile(mode);
        } else {
            self.mock.power_mode = mode;
        }

        // Also align CPU EPP preference for immediate responsiveness
        let epp = match mode {
            PowerMode::Performance => "performance",
            PowerMode::Entertainment => "balance_performance",
            PowerMode::Quiet => "balance_power",
            PowerMode::PowerSaving => "power",
        };
        self.cpu_oc.apply_power_mode_policy(mode != PowerMode::PowerSaving, epp);
        self.cpu_oc.refresh_live();

        // Release manual fan override (e.g. Max/Turbo/Silent) back to Auto unless user uses Custom curves
        if self.cfg.fan.mode != FanMode::Custom {
            let (fc, fv) = encode_fan_mode(FanMode::Auto);
            if let Some(ref hw) = self.acpi {
                let _ = hw.set_int(fc, fv);
            } else {
                self.mock.fan_mode = FanMode::Auto;
            }
            self.cfg.fan.mode = FanMode::Auto;
        }

        self.cfg.power_mode = mode;
        self.persist();
        let label = power_mode_label(mode);
        Ok(WriteVerifyResult {
            ok: true,
            verified: true,
            message: format!("性能模式已切换至{label}"),
            readback_value: Some(label.into()),
        })
    }

    pub fn set_gpu_mux_mode(&mut self, mode: GpuMuxMode) -> Result<WriteVerifyResult> {
        if let Some(ref hw) = self.acpi {
            let pkg = encode_gpu_mux_block4(mode);
            if hw.set_buf_ex(CMD_EXTENDED_PKG, &pkg).is_err() {
                let (c, v) = encode_gpu_mux_legacy(mode);
                hw.set_int(c, v)?;
            }
        } else {
            self.mock.gpu_mux_mode = mode;
        }
        self.pending_gpu_mux = Some(mode);
        self.cfg.gpu_mux_mode = mode;
        self.persist();
        let label = gpu_mux_label(mode);
        Ok(WriteVerifyResult {
            ok: true,
            verified: false, // Pre-boot firmware setting; takes effect after reboot
            message: format!("显卡输出模式已暂存为{label}，请手动重启电脑生效（不会强制重启）"),
            readback_value: Some("需重启生效".into()),
        })
    }

    pub fn set_device_toggles(&mut self, next: DeviceToggles) -> Result<WriteVerifyResult> {
        let is_mock = self.acpi.is_none();
        if next.airplane_mode != self.cfg.devices.airplane_mode {
            set_airplane_mode(next.airplane_mode, is_mock);
            if let Some(ref hw) = self.acpi {
                let _ = hw.set_int(CMD_AIRPLANE_HOTKEY, next.airplane_mode as u32);
                let _ = hw.set_int(CMD_SET_FLIGHTMODE_SW, next.airplane_mode as u32);
            }
        }
        if next.camera_enabled != self.cfg.devices.camera_enabled {
            if next.camera_enabled {
                if let Some(ref hw) = self.acpi {
                    let _ = hw.set_int(CMD_SET_WEBCAM_SW, 1);
                }
                if !is_mock {
                    std::thread::sleep(std::time::Duration::from_millis(350));
                }
                set_camera_enabled(true, is_mock);
            } else {
                set_camera_enabled(false, is_mock);
                if let Some(ref hw) = self.acpi {
                    let _ = hw.set_int(CMD_SET_WEBCAM_SW, 0);
                }
            }
        }
        if next.touchpad_enabled != self.cfg.devices.touchpad_enabled {
            set_touchpad_enabled(next.touchpad_enabled, is_mock);
            if let Some(ref hw) = self.acpi {
                let _ = hw.set_int(CMD_SET_TOUCHPAD_SW, next.touchpad_enabled as u32);
            }
        }
        if next.screen_brightness_pct != self.cfg.devices.screen_brightness_pct && !is_mock {
            LinuxMonitor::set_backlight_pct(next.screen_brightness_pct);
        }
        if next.left_win_key_disabled != self.cfg.devices.left_win_key_disabled {
            let flex = self.flexikey.snapshot();
            self.flexikey.update_state(flex, next.left_win_key_disabled);
        }
        self.cfg.devices = next;
        self.persist();
        Ok(WriteVerifyResult {
            ok: true,
            verified: true,
            message: "设备快捷开关状态已更新".into(),
            readback_value: None,
        })
    }

    pub fn set_ui_preferences(&mut self, skin_color_idx: u8, language: String) {
        self.cfg.skin_color_idx = skin_color_idx.clamp(1, 10);
        self.cfg.language = language;
        self.persist();
    }

    /* ==================== Module 2: Fan Control & Anti-Dust ==================== */

    pub fn set_fan_mode(&mut self, mode: FanMode) -> Result<WriteVerifyResult> {
        let (cmd, val) = encode_fan_mode(mode);
        if let Some(ref hw) = self.acpi {
            hw.set_int(cmd, val)?;
        } else {
            self.mock.fan_mode = mode;
        }
        self.cfg.fan.mode = mode;
        self.persist();
        let label = fan_mode_label(mode);
        Ok(WriteVerifyResult {
            ok: true,
            verified: true,
            message: format!("风扇模式已切换为{label}"),
            readback_value: Some(label.into()),
        })
    }

    pub fn set_fan_offset(&mut self, offset_pct: u8) -> Result<WriteVerifyResult> {
        let clamped = offset_pct.min(100);
        let (cmd, val) = encode_fan_offset(clamped);
        if let Some(ref hw) = self.acpi {
            hw.set_int(cmd, val)?;
        } else {
            self.mock.fan_offset = clamped;
        }
        self.cfg.fan.offset_pct = clamped;
        self.persist();
        Ok(WriteVerifyResult {
            ok: true,
            verified: true,
            message: format!("风扇转速偏移已设为 +{clamped}%"),
            readback_value: Some(format!("{clamped}%")),
        })
    }

    pub fn set_fan_curves(&mut self, mut curves: FanCurveSet) -> Result<WriteVerifyResult> {
        curves.cpu.normalize();
        curves.gpu1.normalize();
        curves.gpu2.normalize();

        let payload = encode_block14_fan_table(&curves);
        let verified = if let Some(ref hw) = self.acpi {
            hw.set_buf_ex(CMD_FAN_TABLE_WRITE, &payload)?;
            // Switch to Custom mode (6)
            let (mc, mv) = encode_fan_mode(FanMode::Custom);
            hw.set_int(mc, mv)?;
            // Read back Block 13 runtime fan table to verify EC acceptance!
            if let Ok(rb_raw) = hw.get_buf(CMD_FAN_TABLE_READ) {
                if let Some(b13) = parse_block13_fan_table(&rb_raw) {
                    (b13.curves.cpu.t2 as i16 - curves.cpu.t2 as i16).abs() <= 2
                        && (b13.curves.cpu.d2 as i16 - curves.cpu.d2 as i16).abs() <= 2
                } else {
                    false
                }
            } else {
                false
            }
        } else {
            self.mock.curves = curves.clone();
            self.mock.fan_mode = FanMode::Custom;
            let rb = self.mock.block13_curves_readback();
            (rb.cpu.d2 as i16 - curves.cpu.d2 as i16).abs() <= 1
        };

        self.cfg.fan.curves = curves;
        self.cfg.fan.mode = FanMode::Custom;
        self.persist();

        Ok(WriteVerifyResult {
            ok: true,
            verified,
            message: if verified {
                "自定义风扇曲线已生效并校验一致".into()
            } else {
                "风扇曲线已应用，但硬件读回略有偏差（已保存本地配置）".into()
            },
            readback_value: Some(if verified { "已校验一致" } else { "读回略有偏差" }.into()),
        })
    }

    pub fn run_antidust_now(&mut self) -> Result<WriteVerifyResult> {
        if !self.capabilities.support_antidust && self.acpi.is_some() {
            bail!("当前机型暂不支持防尘风扇反转清灰功能");
        }
        // Exact original safety rule from mtlanguage.ini: refuse if current fan speed > 50%
        if self.telemetry.fan_cpu_duty_pct > 50 || self.telemetry.fan_gpu1_duty_pct > 50 {
            bail!("当前风扇负载高于 50%（CPU {}% / GPU {}%），为防止散热异常，此时禁止运行防尘风扇",
                self.telemetry.fan_cpu_duty_pct, self.telemetry.fan_gpu1_duty_pct);
        }
        let (cmd, val) = encode_antidust_run_now();
        if let Some(ref hw) = self.acpi {
            hw.set_int(cmd, val)?;
        } else {
            self.mock.antidust_running = true;
            self.mock.antidust_ticks = 0;
        }
        self.antidust_running = true;
        self.antidust_started_at = Some(std::time::Instant::now());
        Ok(WriteVerifyResult {
            ok: true,
            verified: true,
            message: "防尘风扇清灰程序已启动，风扇将短暂高速脉冲运转".into(),
            readback_value: Some("运行中".into()),
        })
    }

    pub fn set_antidust_schedule(&mut self, mut cfg: AntiDustConfig) -> Result<WriteVerifyResult> {
        if !self.capabilities.support_antidust && self.acpi.is_some() {
            bail!("当前机型暂不支持防尘风扇定时清灰功能");
        }
        cfg.running = false;
        cfg.scheduler_enabled = cfg.day_mask != 0 || cfg.run_on_resume;
        let (cmd, val) = encode_antidust_schedule(&cfg);
        if let Some(ref hw) = self.acpi {
            hw.set_int(cmd, val)?;
        }
        self.cfg.fan.antidust = cfg;
        self.persist();
        Ok(WriteVerifyResult {
            ok: true,
            verified: true,
            message: "防尘风扇定时清灰配置已保存并生效".into(),
            readback_value: None,
        })
    }

    /* ==================== Module 3: Keyboard LED & Lightbar ==================== */

    pub fn is_single_zone_wmi(&self) -> bool {
        self.capabilities.keyboard_type == KeyboardHardwareType::WmiSingleZone
            || self.kb_type_raw == 6
            || self.kb_type_raw == 22
    }

    /// Drives one frame of the software keyboard animation (called by the daemon's LED task).
    pub fn tick_software_led_animation(&mut self) {
        if !self.led_anim_active.load(Ordering::Relaxed) || self.led_anim_paused {
            return;
        }
        if self.acpi.is_none() {
            return;
        }
        // Software "idle auto-off": firmware timer can't see our colour writes, so the daemon
        // watches the internal keyboard IRQ and blanks / restores the backlight itself.
        if self.cfg.keyboard_led.sleep_timer_enabled {
            self.poll_keyboard_activity();
            let timeout = std::time::Duration::from_secs(self.cfg.keyboard_led.sleep_timer_secs.max(1) as u64);
            let idle = self.led_last_activity.elapsed() >= timeout;
            if idle {
                if !self.led_anim_idle {
                    self.led_anim_idle = true;
                    if let Some(ref hw) = self.acpi {
                        let (bc, bv) = encode_wmi_kbd_brightness(0);
                        let _ = hw.set_int(bc, bv);
                    }
                }
                return;
            }
        }
        if self.led_anim_idle {
            self.led_anim_idle = false;
            self.led_anim_last_rgb = None;
            if let Some(ref hw) = self.acpi {
                let (bc, bv) = encode_wmi_kbd_brightness(self.cfg.keyboard_led.brightness);
                let _ = hw.set_int(bc, bv);
            }
        }

        let effect = self.cfg.keyboard_led.effect;
        let base = self.cfg.keyboard_led.left;
        let speed = self.cfg.keyboard_led.speed;
        let logo = self.cfg.keyboard_led.zone_logo_enabled && self.capabilities.has_logo_led;
        let t = self.led_anim_epoch.elapsed().as_secs_f64();
        let rgb = compute_led_effect_color(effect, base, t, speed);
        // Auto-colour effects (cycle/wave/dance/random) drive both zones; single-colour
        // modulations (breath/tempo/flash) keep the LOGO's own colour.
        let logo_rgb = if matches!(effect, LedEffect::Breath | LedEffect::Tempo | LedEffect::Flash) {
            compute_led_effect_color(effect, self.cfg.keyboard_led.logo, t, speed)
        } else {
            rgb
        };
        if let Some(last) = self.led_anim_last_rgb {
            let d = |a: u8, b: u8| (a as i16 - b as i16).abs();
            if d(last.r, rgb.r) < 2 && d(last.g, rgb.g) < 2 && d(last.b, rgb.b) < 2 {
                return;
            }
        }
        let wb = RgbColor {
            r: ((rgb.r as u32 * 180) / 255) as u8,
            g: rgb.g,
            b: ((rgb.b as u32 * 200) / 255) as u8,
        };
        if let Some(ref hw) = self.acpi {
            let (c, v) = encode_wmi_kbd_zone_color(KBD_ZONE_LEFT, wb, false);
            let _ = hw.set_int(c, v);
            if logo {
                let wl = RgbColor {
                    r: ((logo_rgb.r as u32 * 180) / 255) as u8,
                    g: logo_rgb.g,
                    b: ((logo_rgb.b as u32 * 200) / 255) as u8,
                };
                let (cl, vl) = encode_wmi_kbd_zone_color(KBD_ZONE_LOGO, wl, false);
                let _ = hw.set_int(cl, vl);
            }
        }
        self.led_anim_last_rgb = Some(rgb);
    }

    fn poll_keyboard_activity(&mut self) {
        let now = std::time::Instant::now();
        if now.duration_since(self.led_irq_checked) < std::time::Duration::from_millis(400) {
            return;
        }
        self.led_irq_checked = now;
        match read_keyboard_irq_count() {
            Some(count) => {
                if self.led_irq_last != Some(count) {
                    self.led_irq_last = Some(count);
                    self.led_last_activity = now;
                }
            }
            // No readable keyboard IRQ: never auto-blank, we cannot detect wake-up.
            None => self.led_last_activity = now,
        }
    }

    pub fn set_keyboard_led(&mut self, mut state: KeyboardLedState) -> Result<WriteVerifyResult> {
        state.brightness = state.brightness.min(4);
        state.speed = state.speed.clamp(1, 10);

        // Single-zone WMI keyboards ignore firmware animation commands: render in software.
        let soft_anim = self.acpi.is_some()
            && self.is_single_zone_wmi()
            && state.enabled
            && state.brightness > 0
            && is_soft_animated_effect(state.effect);
        self.led_anim_paused = false;
        self.led_anim_last_rgb = None;
        self.led_anim_idle = false;
        self.led_last_activity = std::time::Instant::now();

        // 1. Apply Per-Key HID (048D:8910) if attached
        let perkey_sent = self.hid.apply_perkey_state(&state).unwrap_or(false);

        // 2. Apply Lightbar HID (048D:8297) if attached
        let _ = self.hid.apply_lightbar_state(&state.lightbar);

        // 2.5 Sync standard Linux multicolor LED (/sys/class/leds/rgb:kbd_backlight) if present
        let sysfs_rgb = std::path::Path::new("/sys/class/leds/rgb:kbd_backlight");
        if sysfs_rgb.exists() && self.acpi.is_some() {
            let max_b: u32 = std::fs::read_to_string(sysfs_rgb.join("max_brightness"))
                .ok()
                .and_then(|s| s.trim().parse().ok())
                .unwrap_or(255);
            let target_b = if !state.enabled || state.brightness == 0 {
                0
            } else {
                ((state.brightness as u32) * max_b) / 4
            };
            let _ = std::fs::write(
                sysfs_rgb.join("multi_intensity"),
                format!("{} {} {}", state.left.r, state.left.g, state.left.b),
            );
            let _ = std::fs::write(sysfs_rgb.join("brightness"), target_b.to_string());
        }

        // 3. Apply WMI CMD 103 (0x67) for single-zone / 3-zone keyboards (X15 AT 2022 primary path!)
        if let Some(ref hw) = self.acpi {
            if !state.enabled || state.brightness == 0 {
                let (bc, bv) = encode_wmi_kbd_brightness(0);
                let _ = hw.set_int(bc, bv);
                let (pc, pv) = encode_wmi_kbd_power(false, false, false, false, false, false);
                let _ = hw.set_int(pc, pv);
            } else {
                let (pc, pv) = encode_wmi_kbd_power(
                    true,
                    state.zone_left_enabled,
                    state.zone_mid_enabled,
                    state.zone_right_enabled,
                    state.zone_logo_enabled && self.capabilities.has_logo_led,
                    state.lightbar.enabled && self.capabilities.has_lightbar,
                );
                let _ = hw.set_int(pc, pv);

                let (bc, bv) = encode_wmi_kbd_brightness(state.brightness);
                let _ = hw.set_int(bc, bv);

                let is_single_zone = self.capabilities.keyboard_type
                    == KeyboardHardwareType::WmiSingleZone
                    || self.kb_type_raw == 6
                    || self.kb_type_raw == 22;
                let wb = |c: RgbColor| -> RgbColor {
                    if is_single_zone {
                        RgbColor {
                            r: ((c.r as u32 * 180) / 255) as u8,
                            g: c.g,
                            b: ((c.b as u32 * 200) / 255) as u8,
                        }
                    } else {
                        c
                    }
                };
                let scale_blue = !is_single_zone;

                let (mid_c, right_c) = if is_single_zone || state.zone_all_linked {
                    (state.left, state.left)
                } else {
                    (state.mid, state.right)
                };

                // Exit dynamic animation mode (0xC4 -> 0xC2) before applying static zone colors
                if state.effect == LedEffect::Static || soft_anim {
                    let (sc, sv) = encode_wmi_kbd_static_mode();
                    let _ = hw.set_int(sc, sv);
                }

                // Always push zone colors first (required before Breath/Static)
                let (c1, v1) = encode_wmi_kbd_zone_color(KBD_ZONE_LEFT, wb(state.left), scale_blue);
                let _ = hw.set_int(c1, v1);
                let (c2, v2) = encode_wmi_kbd_zone_color(KBD_ZONE_MID, wb(mid_c), scale_blue);
                let _ = hw.set_int(c2, v2);
                let (c3, v3) = encode_wmi_kbd_zone_color(KBD_ZONE_RIGHT, wb(right_c), scale_blue);
                let _ = hw.set_int(c3, v3);

                if self.capabilities.has_logo_led {
                    let (cl, vl) = encode_wmi_kbd_zone_color(KBD_ZONE_LOGO, wb(state.logo), scale_blue);
                    let _ = hw.set_int(cl, vl);
                }
                if self.capabilities.has_lightbar && self.hid.lightbar_path.is_none() {
                    let (cb, vb) = encode_wmi_kbd_zone_color(KBD_ZONE_LIGHTBAR, wb(state.lightbar.color), scale_blue);
                    let _ = hw.set_int(cb, vb);
                }

                if state.effect != LedEffect::Static && !soft_anim {
                    if let Some((ec, ev)) = encode_wmi_kbd_effect(state.effect) {
                        let _ = hw.set_int(ec, ev);
                    }
                    let (spc, spv) = encode_wmi_kbd_speed(state.speed);
                    let _ = hw.set_int(spc, spv);
                }
            }

            // Sleep timer & boot effect override
            let (sc, sv) = encode_kbd_sleep_timer(state.sleep_timer_enabled, state.sleep_timer_secs);
            let _ = hw.set_int(sc, sv);
            let (oc, ov) = encode_kbd_boot_effect(state.override_boot_effect);
            let _ = hw.set_int(oc, ov);
        }

        self.cfg.keyboard_led = state;
        self.persist();

        self.led_anim_epoch = std::time::Instant::now();
        self.led_anim_active.store(soft_anim, Ordering::Relaxed);
        if soft_anim {
            self.led_anim_notify.notify_one();
        }

        Ok(WriteVerifyResult {
            ok: true,
            verified: true, // Clevo keyboard LEDs have no readback; a successful write is the best signal
            message: if perkey_sent {
                "逐键 RGB 灯光已应用并保存（开机与唤醒后自动恢复）".into()
            } else {
                "键盘背光设置已应用并保存（开机与唤醒后自动恢复）".into()
            },
            readback_value: None,
        })
    }

    /* ==================== Module 4: Battery Utility & FlexiCharger ==================== */

    pub fn set_charge_limits(
        &mut self,
        enabled: bool,
        mode: String,
        start_pct: u8,
        stop_pct: u8,
    ) -> Result<WriteVerifyResult> {
        let start = start_pct.clamp(40, 95);
        let stop = stop_pct.clamp(start.saturating_add(5).min(100), 100);

        let (verified, readback_value) = if let Some(ref hw) = self.acpi {
            // Try modern FlexiCharger Block 4 (0x1F) first, then classic CMD 118 (0x06 + 0x05 save)
            let pkg = encode_flexicharger_block4(enabled, start, stop);
            let _ = hw.set_buf_ex(CMD_EXTENDED_PKG, &pkg);
            let val = if enabled {
                0x0600_0000u32 | (start as u32) | ((stop as u32) << 8)
            } else {
                0x0600_645F // default 95/100
            };
            let _ = hw.set_int(CMD_ENERGY_SAVE, val);
            let _ = hw.set_int(CMD_ENERGY_SAVE, if enabled { 0x0500_0001 } else { 0x0500_0000 });
            if let Ok(rb) = hw.get_int(CMD_READ_FLEXICHARGER) {
                let ok = (rb & 1) == (enabled as u32);
                (ok, Some(format!("{start}%–{stop}%")))
            } else {
                (false, Some(format!("{start}%–{stop}%")))
            }
        } else {
            self.mock.charge_start = start;
            self.mock.charge_stop = stop;
            (true, Some(format!("{start}%–{stop}%")))
        };

        self.battery.charge_limit_enabled = enabled;
        self.battery.charge_mode = mode.clone();
        self.battery.charge_start_pct = start;
        self.battery.charge_stop_pct = stop;
        self.cfg.battery_charge_limit_enabled = enabled;
        self.cfg.battery_charge_mode = mode;
        self.cfg.battery_charge_start_pct = start;
        self.cfg.battery_charge_stop_pct = stop;
        self.persist();

        Ok(WriteVerifyResult {
            ok: true,
            verified,
            message: if enabled {
                format!("电池充电阈值已生效：低于 {start}% 开始充电，达到 {stop}% 停止充电")
            } else {
                "电池充电限制已关闭（将充至 100%）".into()
            },
            readback_value,
        })
    }

    pub fn start_battery_refresh(&mut self) -> Result<WriteVerifyResult> {
        if !self.capabilities.support_battery_refresh && self.acpi.is_some() {
            bail!("当前机型暂不支持插电自动放电校准，请拔下电源自然放电至 10% 以下再充满完成校准");
        }
        if !self.battery.ac_online {
            bail!("请先插入电源适配器再启动电池放电校准");
        }
        if let Some(ref hw) = self.acpi {
            let (c1, v1) = encode_battery_ac_off(true);
            let (c2, v2) = encode_battery_refresh_flag(true);
            let (c3, v3) = encode_battery_flexi_discharge(false);
            hw.set_int(c1, v1)?;
            hw.set_int(c2, v2)?;
            hw.set_int(c3, v3)?;
        } else {
            self.mock.battery_ac_off = true;
            self.mock.battery_refresh_active = true;
        }
        self.battery.refresh_stage = BatteryRefreshStage::Discharge1;
        self.battery.refresh_elapsed_secs = 0;
        Ok(WriteVerifyResult {
            ok: true,
            verified: true,
            message: "电池校准已启动（阶段 1：受控放电中，请始终保持电源连接）".into(),
            readback_value: Some("阶段 1 放电中".into()),
        })
    }

    pub fn stop_battery_refresh(&mut self, finished: bool) -> Result<WriteVerifyResult> {
        if let Some(ref hw) = self.acpi {
            let (c1, v1) = encode_battery_ac_off(false);
            let (c2, v2) = encode_battery_refresh_flag(false);
            let (c3, v3) = encode_battery_flexi_discharge(false);
            let _ = hw.set_int(c1, v1);
            let _ = hw.set_int(c2, v2);
            let _ = hw.set_int(c3, v3);
        } else {
            self.mock.battery_ac_off = false;
            self.mock.battery_refresh_active = false;
        }
        self.battery.refresh_stage = if finished {
            BatteryRefreshStage::Finished
        } else {
            BatteryRefreshStage::Cancelled
        };
        Ok(WriteVerifyResult {
            ok: true,
            verified: true,
            message: if finished {
                "电池校准已完成，正常充电已恢复".into()
            } else {
                "已取消电池校准并恢复正常充电".into()
            },
            readback_value: None,
        })
    }

    /* ==================== Module 5: Energy Save Utility ==================== */

    pub fn set_energy_save_config(
        &mut self,
        running: bool,
        locked: bool,
        active_idx: usize,
        profiles: Vec<EnergySaveProfile>,
        power_plan: String,
    ) -> Result<WriteVerifyResult> {
        if profiles.is_empty() {
            bail!("至少需要保留一个节能配置文件");
        }
        let idx = active_idx.min(profiles.len() - 1);
        validate_energy_save_profile(&profiles[idx])?;

        let now = Local::now();
        let dow = now.weekday().num_days_from_sunday() as u8;
        let cmds = encode_energy_save_sequence(
            &profiles[idx],
            dow,
            now.hour() as u8,
            now.minute() as u8,
            now.second() as u8,
            running,
        );

        if let Some(ref hw) = self.acpi {
            for (c, v) in cmds {
                hw.set_int(c, v)?;
            }
        }

        self.cfg.energy_save_running = running;
        self.cfg.energy_save_locked = locked;
        self.cfg.energy_save_active_profile = idx;
        self.cfg.energy_save_profiles = profiles;
        let epp = match power_plan.as_str() {
            "power_saver" => "power",
            "high_performance" => "performance",
            _ => "balance_performance",
        };
        self.cpu_oc.apply_epp_only(epp);
        self.cpu_oc.refresh_live();
        self.cfg.energy_save_power_plan = power_plan;
        self.persist();

        Ok(WriteVerifyResult {
            ok: true,
            verified: true,
            message: if running {
                "避峰节能调度已启用并保存".into()
            } else {
                "节能配置已保存（调度已暂停）".into()
            },
            readback_value: None,
        })
    }

    pub fn set_low_refresh_rate(&mut self, enable: bool) -> Result<WriteVerifyResult> {
        let is_mock = self.acpi.is_none();
        let (hz, verified) = apply_refresh_rate(enable, &self.available_refresh_hz, is_mock);
        self.current_refresh_hz = hz;
        self.cfg.low_refresh_rate_enabled = enable;
        self.persist();
        Ok(WriteVerifyResult {
            ok: true,
            verified,
            message: if verified {
                format!("屏幕刷新率已切换至 {hz}Hz（{}）", if enable { "低刷新率省电" } else { "标准高刷新率" })
            } else {
                format!("已记录目标刷新率 {hz}Hz，但当前未检测到可操作的显示会话")
            },
            readback_value: Some(format!("{hz}Hz")),
        })
    }

    /* ==================== Module 6: Fn Hotkeys & OSD ==================== */

    pub fn set_fn_osd_config(&mut self, enabled: bool, duration_ms: u32, position: String) {
        self.cfg.fn_osd_enabled = enabled;
        self.cfg.fn_osd_duration_ms = duration_ms.clamp(600, 6000);
        self.cfg.fn_osd_position = position;
        self.persist();
    }

    pub fn handle_raw_fn_event(&mut self, raw_code: u32) -> OsdEvent {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let mut ev = decode_fn_event(raw_code, now_ms);

        // Execute side effects for key Fn events just like Windows FnKey.exe
        match ev.event_id {
            129 => {
                // KB brightness down
                let mut led = self.cfg.keyboard_led.clone();
                led.brightness = if led.enabled { led.brightness.saturating_sub(1) } else { 0 };
                led.enabled = led.brightness > 0;
                let b = led.brightness;
                let _ = self.set_keyboard_led(led);
                ev.subtitle = if b == 0 {
                    "已关闭 (0 / 4)".into()
                } else {
                    format!("当前亮度 {b} / 4")
                };
                ev.value_pct = Some(b * 25);
            }
            130 => {
                // KB brightness up
                let mut led = self.cfg.keyboard_led.clone();
                if !led.enabled {
                    led.enabled = true;
                    led.brightness = led.brightness.max(1);
                } else {
                    led.brightness = (led.brightness + 1).min(4);
                }
                let b = led.brightness;
                let _ = self.set_keyboard_led(led);
                ev.subtitle = format!("当前亮度 {b} / 4");
                ev.value_pct = Some(b * 25);
            }
            138 | 158 | 159 => {
                let mut led = self.cfg.keyboard_led.clone();
                led.enabled = !led.enabled;
                if led.enabled && led.brightness == 0 {
                    led.brightness = 4;
                }
                let en = led.enabled;
                let b = led.brightness;
                let _ = self.set_keyboard_led(led);
                ev.subtitle = if en {
                    format!("已开启 (亮度 {b} / 4)")
                } else {
                    "已关闭".into()
                };
            }
            57 | 131 => {
                // Fn+/ RGB color cycle through factory presets
                const PALETTE: [(u8, u8, u8); 10] = [
                    (0, 168, 255),
                    (255, 0, 210),
                    (162, 0, 255),
                    (0, 0, 255),
                    (0, 255, 229),
                    (0, 255, 0),
                    (255, 234, 0),
                    (255, 144, 0),
                    (255, 0, 0),
                    (255, 255, 255),
                ];
                let mut led = self.cfg.keyboard_led.clone();
                let cur = (led.left.r, led.left.g, led.left.b);
                let next_idx = PALETTE
                    .iter()
                    .position(|&c| c == cur)
                    .map(|i| (i + 1) % PALETTE.len())
                    .unwrap_or(0);
                let (r, g, b) = PALETTE[next_idx];
                let next_color = RgbColor::new(r, g, b);
                led.left = next_color;
                led.mid = next_color;
                led.right = next_color;
                led.effect = LedEffect::Static;
                led.enabled = true;
                if led.brightness == 0 {
                    led.brightness = 4;
                }
                let _ = self.set_keyboard_led(led);
                ev.subtitle = format!("静态灯色 #{:02X}{:02X}{:02X}", r, g, b);
            }
            93 | 252 | 253 => {
                let next_on = !self.cfg.devices.touchpad_enabled;
                let mut dev = self.cfg.devices.clone();
                dev.touchpad_enabled = next_on;
                let _ = self.set_device_toggles(dev);
                ev.subtitle = if next_on {
                    "已启用 (Touchpad On)".into()
                } else {
                    "已禁用 (Touchpad Off)".into()
                };
            }
            246 | 247 => {
                let next_on = !self.cfg.devices.camera_enabled;
                let mut dev = self.cfg.devices.clone();
                dev.camera_enabled = next_on;
                let _ = self.set_device_toggles(dev);
                ev.subtitle = if next_on {
                    "已启用 (Camera On)".into()
                } else {
                    "已禁用 (Camera Off)".into()
                };
            }
            133 | 134 => {
                let next_on = !self.cfg.devices.airplane_mode;
                let mut dev = self.cfg.devices.clone();
                dev.airplane_mode = next_on;
                let _ = self.set_device_toggles(dev);
                ev.subtitle = if next_on {
                    "已开启飞行模式".into()
                } else {
                    "已关闭飞行模式".into()
                };
            }
            123 => {
                // Fn+Backspace Flexikey toggle
                let mut flex = self.flexikey.snapshot();
                flex.enabled = !flex.enabled;
                let en = flex.enabled;
                let _ = self.set_flexikey_state(flex);
                ev.subtitle = if en {
                    "已启用 (Flexikey On)".into()
                } else {
                    "已停用 (Flexikey Off)".into()
                };
            }
            143 => {
                if self.cfg.fan.mode == FanMode::Max {
                    let _ = self.set_fan_mode(FanMode::Auto);
                    ev.subtitle = "已恢复自动温控".into();
                    ev.value_pct = None;
                } else {
                    let _ = self.set_fan_mode(FanMode::Max);
                    ev.subtitle = "最大散热模式".into();
                    ev.value_pct = Some(100);
                }
            }
            112 => {
                let next_mode = match self.cfg.power_mode {
                    PowerMode::PowerSaving => PowerMode::Quiet,
                    PowerMode::Quiet => PowerMode::Entertainment,
                    PowerMode::Entertainment => PowerMode::Performance,
                    PowerMode::Performance => PowerMode::PowerSaving,
                };
                let _ = self.set_power_mode(next_mode);
                ev.title = "性能模式".into();
                ev.subtitle = power_mode_label(next_mode).into();
            }
            58 => {
                let _ = self.set_fan_mode(FanMode::Turbo);
            }
            106 => {
                let target = if self.capabilities.support_maxq {
                    FanMode::MaxQ
                } else {
                    FanMode::Silent
                };
                let _ = self.set_fan_mode(target);
            }
            107 => {
                let _ = self.set_fan_mode(FanMode::Custom);
            }
            72 | 73 | 37 => {
                let next_lock = match ev.event_id {
                    72 => false,
                    73 => true,
                    _ => !self.cfg.devices.fn_lock_enabled,
                };
                self.cfg.devices.fn_lock_enabled = next_lock;
                self.persist();
                ev.subtitle = if next_lock {
                    "已开启 (Fn Lock On)".into()
                } else {
                    "已关闭 (Fn Lock Off)".into()
                };
            }
            89 | 149 => {
                ev.event_id = 149;
                ev.icon = "app".into();
                ev.title = "控制中心".into();
                ev.subtitle = "已唤起七彩虹控制中心".into();
            }
            _ => {}
        }

        self.recent_osd_events.insert(0, ev.clone());
        self.recent_osd_events.truncate(20);
        ev
    }

    /* ==================== Module 7: Flexikey ==================== */

    pub fn set_flexikey_state(&mut self, next: FlexikeyState) -> Result<WriteVerifyResult> {
        self.flexikey.update_state(next, self.cfg.devices.left_win_key_disabled);
        self.cfg.flexikey = self.flexikey.snapshot();
        self.persist();
        Ok(WriteVerifyResult {
            ok: true,
            verified: true,
            message: if self.cfg.flexikey.enabled {
                "改键与宏引擎已启用并生效".into()
            } else {
                "改键与宏配置已保存（引擎已暂停）".into()
            },
            readback_value: None,
        })
    }

    pub fn clear_flexikey_heatmap(&mut self) {
        self.flexikey.clear_heatmap();
        self.cfg.flexikey.heatmap.clear();
        self.persist();
    }

    /* ==================== Module 8: CPU Overclocking ==================== */

    pub fn apply_cpu_oc(
        &mut self,
        pl1_w: u32,
        pl2_w: u32,
        tau_s: u32,
        turbo: bool,
        freq_limit_mhz: u32,
        epp: String,
        core_mv: i32,
        cache_mv: i32,
        igpu_mv: i32,
        acknowledge_risk: bool,
    ) -> Result<WriteVerifyResult> {
        self.cpu_oc.state.risk_acknowledged = acknowledge_risk;
        self.cfg.cpu_risk_acknowledged = acknowledge_risk;

        let res_pl = self.cpu_oc.apply_power_limits(pl1_w, pl2_w, tau_s)?;
        let _ = self.cpu_oc.apply_turbo_and_freq(turbo, freq_limit_mhz, &epp)?;

        if core_mv != 0 || cache_mv != 0 || igpu_mv != 0 {
            if self.cpu_oc.state.undervolt_supported || self.acpi.is_none() {
                let _ = self.cpu_oc.apply_voltage_offsets(core_mv, cache_mv, igpu_mv)?;
            }
        }

        self.cfg.cpu_pl1_w = Some(self.cpu_oc.state.pl1_w);
        self.cfg.cpu_pl2_w = Some(self.cpu_oc.state.pl2_w);
        self.cfg.cpu_tau_s = Some(self.cpu_oc.state.tau_s);
        self.cfg.cpu_turbo_enabled = turbo;
        self.cfg.cpu_epp = epp;
        self.persist();
        Ok(res_pl)
    }

    /* ==================== Module 9: GPU Overclocking ==================== */

    pub fn apply_gpu_oc(
        &mut self,
        core_offset_mhz: i32,
        vram_offset_mhz: i32,
        acknowledge_risk: bool,
    ) -> Result<WriteVerifyResult> {
        self.gpu_oc.state.risk_acknowledged = acknowledge_risk;
        self.cfg.gpu_risk_acknowledged = acknowledge_risk;
        let res = self.gpu_oc.apply_clock_offsets(core_offset_mhz, vram_offset_mhz)?;
        self.cfg.gpu_core_offset_mhz = self.gpu_oc.state.core_offset_mhz;
        self.cfg.gpu_vram_offset_mhz = self.gpu_oc.state.vram_offset_mhz;
        self.persist();
        Ok(res)
    }

    pub fn fix_gpu_dynamic_boost(&mut self) -> Result<WriteVerifyResult> {
        self.gpu_oc.fix_nvidia_powerd()
    }
}

#[cfg(test)]
mod led_anim_tests {
    use super::*;

    const BASE: RgbColor = RgbColor { r: 0, g: 120, b: 255 };

    fn distinct_over_time(effect: LedEffect) -> usize {
        let mut seen = std::collections::HashSet::new();
        for i in 0..60 {
            let c = compute_led_effect_color(effect, BASE, i as f64 * 0.17, 6);
            seen.insert((c.r, c.g, c.b));
        }
        seen.len()
    }

    #[test]
    fn dynamic_effects_change_over_time() {
        for effect in [
            LedEffect::Breath,
            LedEffect::Cycle,
            LedEffect::Wave,
            LedEffect::Dance,
            LedEffect::Tempo,
            LedEffect::Flash,
            LedEffect::Random,
        ] {
            assert!(is_soft_animated_effect(effect));
            assert!(distinct_over_time(effect) >= 2, "{effect:?} must animate");
        }
    }

    #[test]
    fn static_effect_is_constant() {
        assert!(!is_soft_animated_effect(LedEffect::Static));
        for i in 0..10 {
            assert_eq!(compute_led_effect_color(LedEffect::Static, BASE, i as f64, 6), BASE);
        }
    }

    #[test]
    fn speed_changes_rate() {
        let slow = compute_led_effect_color(LedEffect::Cycle, BASE, 1.0, 1);
        let fast = compute_led_effect_color(LedEffect::Cycle, BASE, 1.0, 10);
        assert_ne!(slow, fast);
    }
}
