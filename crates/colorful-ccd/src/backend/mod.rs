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
    apply_refresh_rate, probe_refresh_rates_opt, set_airplane_mode, set_camera_enabled,
    set_touchpad_enabled, validate_energy_save_profile, PowerHistory,
};
use crate::backend::flexikey::{FlexikeyEngine, FlexikeyStopHandle};
use crate::backend::gpu_oc::{apply_gpu_oc_nvidia_settings, GpuOcController};
use crate::backend::hid::HidRgbDevices;
use crate::backend::mock::MockHardware;
use crate::backend::monitor::LinuxMonitor;
use crate::config::{load_config, save_config, PersistedConfig};

use anyhow::{bail, Result};
use cc_protocol::dchu::*;
use cc_protocol::types::*;
use chrono::{Datelike, Local, Timelike};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc::UnboundedSender, Notify};
use tracing::{debug, info, warn};

/// Deferred USB webcam authorization performed after EC power-on without holding the engine lock.
pub struct PendingCameraEnable {
    seq_counter: Arc<AtomicU64>,
    expected_seq: u64,
}

impl PendingCameraEnable {
    /// Wait for USB enumeration outside the engine lock, then authorize the camera unless
    /// a newer camera toggle has already superseded this request.
    pub async fn finish(self) -> bool {
        tokio::time::sleep(std::time::Duration::from_millis(350)).await;
        if self.seq_counter.load(Ordering::SeqCst) == self.expected_seq {
            tokio::task::spawn_blocking(|| set_camera_enabled(true, false))
                .await
                .unwrap_or(false)
        } else {
            true
        }
    }

    #[cfg(test)]
    pub(crate) fn is_still_current(&self) -> bool {
        self.seq_counter.load(Ordering::SeqCst) == self.expected_seq
    }
}

/// All slow/blocking external operations extracted from `set_device_toggles` so they run
/// OUTSIDE `Mutex<ControlCenterEngine>`.
pub struct PendingDeviceWork {
    pub is_mock: bool,
    pub airplane_rfkill: Option<bool>,
    pub camera_disable_usb: bool,
    pub camera_enable: Option<PendingCameraEnable>,
    pub touchpad_xinput: Option<bool>,
    pub flexikey_stop: Option<FlexikeyStopHandle>,
}

impl PendingDeviceWork {
    pub fn is_empty(&self) -> bool {
        self.airplane_rfkill.is_none()
            && !self.camera_disable_usb
            && self.camera_enable.is_none()
            && self.touchpad_xinput.is_none()
            && self.flexikey_stop.is_none()
    }

    /// Execute all blocking external subprocesses / thread joins outside the global Mutex,
    /// returning an updated honest `WriteVerifyResult`.
    pub async fn finish(self, mut base: WriteVerifyResult) -> WriteVerifyResult {
        let is_mock = self.is_mock;
        let airplane = self.airplane_rfkill;
        let cam_disable = self.camera_disable_usb;
        let touchpad = self.touchpad_xinput;
        let flex_stop = self.flexikey_stop;

        let (airplane_ok, cam_disable_ok, touchpad_ok) = tokio::task::spawn_blocking(move || {
            if let Some(h) = flex_stop {
                h.finish();
            }
            let air = airplane.map(|en| set_airplane_mode(en, is_mock));
            let cam = if cam_disable {
                Some(set_camera_enabled(false, is_mock))
            } else {
                None
            };
            let tp = touchpad.map(|en| set_touchpad_enabled(en, is_mock));
            (air, cam, tp)
        })
        .await
        .unwrap_or((None, None, None));

        let cam_enable_ok = if let Some(pending) = self.camera_enable {
            Some(pending.finish().await)
        } else {
            None
        };

        let mut unverified_reasons: Vec<&'static str> = Vec::new();
        if touchpad_ok == Some(false) {
            unverified_reasons.push("触控板 xinput 未能校验（可能无活跃 X11 会话或处于 Wayland）");
        }
        if airplane_ok == Some(false) {
            unverified_reasons.push("飞行模式 rfkill 命令执行失败");
        }
        if cam_disable_ok == Some(false) || cam_enable_ok == Some(false) {
            unverified_reasons.push("USB 摄像头 sysfs 授权节点未命中或校验失败");
        }

        if !unverified_reasons.is_empty() {
            base.verified = false;
            base.message = format!(
                "设备开关配置已保存，但部分系统同步未校验通过：{}",
                unverified_reasons.join("；")
            );
        }
        base
    }
}

/// Outcome of blocking external commands run outside the global Mutex during restore.
pub struct RestoreExternalOutcome {
    pub refresh_update: Option<(u32, Option<Vec<u32>>)>,
    pub gpu_oc_applied: Option<(i32, i32)>,
    pub gpu_oc_failed: bool,
}

/// Deferred external commands from `restore_persisted_state_deferred` so `sleep-resume`
/// never executes blocking `xrandr`/`xinput`/`rfkill`/`nvidia-settings` subprocesses while holding the global Mutex.
pub struct PendingRestoreExternal {
    pub is_mock: bool,
    pub camera_enabled: bool,
    pub airplane_mode: bool,
    pub touchpad_enabled: bool,
    pub low_refresh_rate_enabled: bool,
    pub available_refresh_hz: Vec<u32>,
    pub gpu_oc_fallback: Option<(i32, i32)>,
}

impl PendingRestoreExternal {
    pub fn run_blocking(self) -> RestoreExternalOutcome {
        let mut outcome = RestoreExternalOutcome {
            refresh_update: None,
            gpu_oc_applied: None,
            gpu_oc_failed: false,
        };
        if self.is_mock {
            return outcome;
        }
        if let Some((c, m)) = self.gpu_oc_fallback {
            match apply_gpu_oc_nvidia_settings(c, m) {
                Ok(res) => {
                    info!("Restored GPU clock offsets via nvidia-settings: {}", res.message);
                    outcome.gpu_oc_applied = Some((c, m));
                }
                Err(e) => {
                    warn!("Restore GPU clock offsets via nvidia-settings failed: {e}");
                    outcome.gpu_oc_failed = true;
                }
            }
        }
        set_camera_enabled(self.camera_enabled, false);
        set_airplane_mode(self.airplane_mode, false);
        if !self.touchpad_enabled {
            let _ = set_touchpad_enabled(false, false);
        }
        if self.low_refresh_rate_enabled {
            let (hz, _verified, fresh) =
                apply_refresh_rate(true, &self.available_refresh_hz, false);
            outcome.refresh_update = Some((hz, fresh));
        }
        outcome
    }
}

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
    pub display_session_synced: bool,
    pub recent_osd_events: Vec<OsdEvent>,
    pub antidust_running: bool,
    pub antidust_started_at: Option<std::time::Instant>,
    camera_toggle_seq: Arc<AtomicU64>,
    /// Software keyboard-backlight animation (single-zone WMI keyboards ignore firmware effects).
    pub led_anim_active: Arc<AtomicBool>,
    pub led_anim_notify: Arc<Notify>,
    pub led_anim_epoch: std::time::Instant,
    pub led_anim_last_rgb: Option<RgbColor>,
    pub led_anim_last_logo_rgb: Option<RgbColor>,
    pub led_anim_paused: bool,
    /// Software idle-off ("无操作自动熄灯") bookkeeping while an animated effect is running.
    pub led_anim_idle: bool,
    pub led_last_activity: std::time::Instant,
    pub led_irq_last: Option<u64>,
    pub led_irq_checked: std::time::Instant,
}

fn classify_keyboard_type(has_perkey_hid: bool, kb_type_raw: u8) -> KeyboardHardwareType {
    if has_perkey_hid {
        KeyboardHardwareType::HidPerKey8910
    } else if matches!(kb_type_raw, 3 | 19 | 35 | 51 | 243) {
        KeyboardHardwareType::WmiThreeZone
    } else {
        // Single-zone WMI (including kb_type_raw 6 on Colorful X15 AT 22 and 22) & fallback
        KeyboardHardwareType::WmiSingleZone
    }
}

fn rgb_changed(last: Option<RgbColor>, next: RgbColor) -> bool {
    match last {
        None => true,
        Some(prev) => {
            let d = |a: u8, b: u8| (a as i16 - b as i16).abs();
            d(prev.r, next.r) >= 2 || d(prev.g, next.g) >= 2 || d(prev.b, next.b) >= 2
        }
    }
}

fn decide_led_anim_updates(
    last_main: Option<RgbColor>,
    next_main: RgbColor,
    logo_enabled: bool,
    last_logo: Option<RgbColor>,
    next_logo: RgbColor,
) -> (bool, bool) {
    let main_changed = rgb_changed(last_main, next_main);
    let logo_changed = logo_enabled && rgb_changed(last_logo, next_logo);
    (main_changed, logo_changed)
}

/// Execute WMI keyboard LED writes through `set_int`.
/// Critical writes (power, brightness, static/effect mode, primary zone colors) fail fast with a
/// Chinese step label; non-critical writes (LOGO, lightbar, speed, sleep timer, boot override, and
/// secondary mirror zones on single-zone keyboards) degrade into Chinese warning strings.
fn apply_wmi_keyboard_led<F>(
    state: &KeyboardLedState,
    caps: &HardwareCapabilities,
    is_single_zone: bool,
    soft_anim: bool,
    has_hid_lightbar: bool,
    mut set_int: F,
) -> std::result::Result<Vec<&'static str>, &'static str>
where
    F: FnMut(u32, u32) -> Result<u32>,
{
    let mut warnings = Vec::new();

    if !state.enabled || state.brightness == 0 {
        let (bc, bv) = encode_wmi_kbd_brightness(0);
        set_int(bc, bv).map_err(|e| {
            warn!("Keyboard LED brightness-off write failed: {e}");
            "亮度"
        })?;
        let (pc, pv) = encode_wmi_kbd_power(false, false, false, false, false, false);
        set_int(pc, pv).map_err(|e| {
            warn!("Keyboard LED power-off write failed: {e}");
            "主电源"
        })?;
    } else {
        let (pc, pv) = encode_wmi_kbd_power(
            true,
            state.zone_left_enabled,
            state.zone_mid_enabled,
            state.zone_right_enabled,
            state.zone_logo_enabled && caps.has_logo_led,
            state.lightbar.enabled && caps.has_lightbar,
        );
        set_int(pc, pv).map_err(|e| {
            warn!("Keyboard LED power-on write failed: {e}");
            "主电源"
        })?;

        let (bc, bv) = encode_wmi_kbd_brightness(state.brightness);
        set_int(bc, bv).map_err(|e| {
            warn!("Keyboard LED brightness write failed: {e}");
            "亮度"
        })?;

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
            set_int(sc, sv).map_err(|e| {
                warn!("Keyboard LED static mode write failed: {e}");
                "静态模式"
            })?;
        }

        // Always push zone colors first (required before Breath/Static)
        let (c1, v1) = encode_wmi_kbd_zone_color(KBD_ZONE_LEFT, wb(state.left), scale_blue);
        set_int(c1, v1).map_err(|e| {
            warn!("Keyboard LED primary zone color write failed: {e}");
            "主区颜色"
        })?;

        let (c2, v2) = encode_wmi_kbd_zone_color(KBD_ZONE_MID, wb(mid_c), scale_blue);
        if is_single_zone {
            if let Err(e) = set_int(c2, v2) {
                warn!("Keyboard LED mid-zone mirror write failed: {e}");
                warnings.push("中区颜色同步失败");
            }
        } else {
            set_int(c2, v2).map_err(|e| {
                warn!("Keyboard LED mid-zone color write failed: {e}");
                "中区颜色"
            })?;
        }

        let (c3, v3) = encode_wmi_kbd_zone_color(KBD_ZONE_RIGHT, wb(right_c), scale_blue);
        if is_single_zone {
            if let Err(e) = set_int(c3, v3) {
                warn!("Keyboard LED right-zone mirror write failed: {e}");
                warnings.push("右区颜色同步失败");
            }
        } else {
            set_int(c3, v3).map_err(|e| {
                warn!("Keyboard LED right-zone color write failed: {e}");
                "右区颜色"
            })?;
        }

        if caps.has_logo_led {
            let (cl, vl) = encode_wmi_kbd_zone_color(KBD_ZONE_LOGO, wb(state.logo), scale_blue);
            if let Err(e) = set_int(cl, vl) {
                warn!("Keyboard LOGO LED write failed: {e}");
                warnings.push("LOGO 灯写入失败");
            }
        }
        if caps.has_lightbar && !has_hid_lightbar {
            let (cb, vb) = encode_wmi_kbd_zone_color(KBD_ZONE_LIGHTBAR, wb(state.lightbar.color), scale_blue);
            if let Err(e) = set_int(cb, vb) {
                warn!("Keyboard WMI lightbar write failed: {e}");
                warnings.push("灯条写入失败");
            }
        }

        if state.effect != LedEffect::Static && !soft_anim {
            if let Some((ec, ev)) = encode_wmi_kbd_effect(state.effect) {
                set_int(ec, ev).map_err(|e| {
                    warn!("Keyboard LED firmware effect write failed: {e}");
                    "灯效模式"
                })?;
            }
            let (spc, spv) = encode_wmi_kbd_speed(state.speed);
            if let Err(e) = set_int(spc, spv) {
                warn!("Keyboard LED effect speed write failed: {e}");
                warnings.push("动画速度写入失败");
            }
        }
    }

    // Sleep timer & boot effect override (non-critical auxiliary firmware flags)
    let (sc, sv) = encode_kbd_sleep_timer(state.sleep_timer_enabled, state.sleep_timer_secs);
    if let Err(e) = set_int(sc, sv) {
        warn!("Keyboard LED sleep timer write failed: {e}");
        warnings.push("休眠定时写入失败");
    }
    let (oc, ov) = encode_kbd_boot_effect(state.override_boot_effect);
    if let Err(e) = set_int(oc, ov) {
        warn!("Keyboard LED boot effect override write failed: {e}");
        warnings.push("开机灯效覆写写入失败");
    }

    Ok(warnings)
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

pub(crate) fn gpu_mux_label(mode: GpuMuxMode) -> &'static str {
    match mode {
        GpuMuxMode::Integrated => "集显省电模式",
        GpuMuxMode::Discrete => "独显直连模式",
        GpuMuxMode::MsHybrid => "混合输出模式",
        GpuMuxMode::Dds => "动态混合模式 (DDS)",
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

pub fn read_boot_id() -> Option<String> {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn probe_prime_profile() -> Option<String> {
    let out = Command::new("prime-select").arg("query").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let val = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if val.is_empty() { None } else { Some(val) }
}

fn prime_conflict_hint(prime_profile: Option<&str>, target: GpuMuxMode) -> Option<String> {
    let profile = prime_profile?;
    match (profile, target) {
        ("nvidia", GpuMuxMode::Integrated) => Some(
            "提示：当前 Linux 图形配置 prime-select=nvidia，切换至纯集显前建议确认驱动配置以免黑屏".into(),
        ),
        ("intel", GpuMuxMode::Discrete) => Some(
            "提示：当前 Linux 图形配置 prime-select=intel，切换至独显直连后建议执行 prime-select nvidia 或 on-demand".into(),
        ),
        ("on-demand", GpuMuxMode::Integrated) => Some(
            "提示：当前 Linux 图形配置 prime-select=on-demand，切换至纯集显后独显将不可见".into(),
        ),
        ("on-demand", GpuMuxMode::Discrete) => Some(
            "提示：当前 Linux 图形配置 prime-select=on-demand，独显直连模式下显示输出将由独显直接接管".into(),
        ),
        _ => None,
    }
}

/// Reconcile persisted `pending_gpu_mux_mode` against real hardware `actual_mux` and kernel `boot_id`.
/// Returns `true` if `cfg` was mutated and must be persisted to disk.
pub(crate) fn reconcile_gpu_mux_on_boot(
    cfg: &mut PersistedConfig,
    actual_mux: GpuMuxMode,
    current_boot_id: Option<&str>,
) -> bool {
    let mut dirty = false;

    if let Some(target) = cfg.pending_gpu_mux_mode {
        let same_boot = match (cfg.pending_gpu_mux_boot_id.as_deref(), current_boot_id) {
            (Some(saved), Some(cur)) => saved == cur,
            _ => false,
        };

        if same_boot {
            // Daemon restarted without a machine reboot: preserve pending target & boot_id
            if cfg.gpu_mux_mode != actual_mux {
                cfg.gpu_mux_mode = actual_mux;
                dirty = true;
            }
        } else if actual_mux == target {
            // Machine rebooted and BIOS applied the requested GPU MUX mode!
            info!(
                "GPU MUX switch verified after reboot: now active in {:?}",
                actual_mux
            );
            cfg.gpu_mux_mode = actual_mux;
            cfg.pending_gpu_mux_mode = None;
            cfg.pending_gpu_mux_boot_id = None;
            cfg.last_gpu_mux_error = None;
            dirty = true;
        } else {
            // Machine rebooted, but BIOS did NOT apply the requested GPU MUX mode!
            let msg = format!(
                "上次请求的显卡输出模式切换（{}）重启后未生效，当前硬件仍处于{}。请检查 BIOS 显卡模式选项或重试切换。",
                gpu_mux_label(target),
                gpu_mux_label(actual_mux)
            );
            warn!("{msg}");
            cfg.gpu_mux_mode = actual_mux;
            cfg.pending_gpu_mux_mode = None;
            cfg.pending_gpu_mux_boot_id = None;
            cfg.last_gpu_mux_error = Some(msg);
            dirty = true;
        }
    } else if cfg.gpu_mux_mode != actual_mux {
        cfg.gpu_mux_mode = actual_mux;
        dirty = true;
    }

    dirty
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
    #[allow(dead_code)]
    pub fn init(config_path: PathBuf, force_mock: bool, force_write: bool) -> Self {
        Self::init_with_launch_channel(config_path, force_mock, force_write, None)
    }

    pub fn init_with_launch_channel(
        config_path: PathBuf,
        force_mock: bool,
        force_write: bool,
        launch_tx: Option<UnboundedSender<String>>,
    ) -> Self {
        let cfg_exists = config_path.exists();
        let mut cfg = load_config(&config_path);
        let mut config_dirty = cfg.fan.antidust.running;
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

        // M9: Do NOT preload cfg GPU offsets into gpu_oc.state before hardware write succeeds!
        let mut gpu_oc = GpuOcController::probe(is_mock);
        gpu_oc.state.risk_acknowledged = cfg.gpu_risk_acknowledged;

        let (current_refresh_hz, available_refresh_hz, display_session_synced) = if is_mock {
            (144, vec![60, 144], true)
        } else {
            match probe_refresh_rates_opt() {
                Some((cur, avail)) => (cur, avail, true),
                None => (144, vec![60, 144], false),
            }
        };

        // Read FlexiCharger / webcam initial values ONLY when no config file exists yet
        if let Some(ref hw) = acpi {
            if !cfg_exists {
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
                if let Ok(cam_sw) = hw.get_int(CMD_GET_WEBCAM_SW) {
                    if cam_sw <= 1 {
                        cfg.devices.camera_enabled = cam_sw == 1;
                    }
                }
            }
        }

        // M2: Honest battery initialization (mock fills simulated battery; real hardware reads sysfs + PK07)
        let mut battery = if is_mock {
            mock.mock_battery_state(&cfg)
        } else {
            let mut b = BatteryState::default();
            b.charge_limit_enabled = cfg.battery_charge_limit_enabled;
            b.charge_mode = cfg.battery_charge_mode.clone();
            b.charge_start_pct = cfg.battery_charge_start_pct;
            b.charge_stop_pct = cfg.battery_charge_stop_pct;
            b.last_refresh_date = cfg.battery_last_refresh_date.clone();
            LinuxMonitor::read_battery_sysfs(&mut b);
            if let Some(ref hw) = acpi {
                if let Some(b7) = hw
                    .get_buf(CMD_BATTERY_PKG)
                    .ok()
                    .and_then(|raw| parse_block7_battery(&raw))
                {
                    if b7.cycle_count > 0 {
                        b.cycle_count = b7.cycle_count as u32;
                        b.cycle_count_known = true;
                    }
                    if let Some(mdate) = b7.manufacture_date_str() {
                        b.manufacture_date = Some(mdate);
                    }
                    if b7.pf_status != 0 {
                        b.verdict = BatteryHealthVerdict::PermanentFailure;
                    }
                }
            }
            b
        };

        // B1: Probe GPU MUX via PK04(0x15), fallback to PCI, and reconcile pending target with boot_id
        let mut kb_type_raw = 3u8;
        let capabilities = if let Some(ref hw) = acpi {
            let (vendor, product, board, bios) = hw.dmi_strings();
            let block13 = hw.get_buf(CMD_FAN_TABLE_READ).ok().and_then(|b| parse_block13_fan_table(&b));
            let wmi96 = hw.get_int(CMD_FEATURE_FLAGS_96).unwrap_or(0);
            let wmi122 = hw.get_int(CMD_FEATURE_FLAGS_122).unwrap_or(0);
            let uwp_flags = hw.get_int(CMD_FEATURE_UWP_FLAGS).unwrap_or(0);

            let (actual_mux, supported_mux_modes) = match hw
                .set_buf_ex(CMD_EXTENDED_PKG, &encode_gpu_mux_query_block4())
                .ok()
                .and_then(|out| parse_gpu_mux_query_block4(&out))
            {
                Some((cur, modes)) => {
                    info!("PK04(0x15) GPU MUX probe: current={cur:?}, supported={modes:?}");
                    (cur, modes)
                }
                None => {
                    let fallback = detect_active_gpu_mux().unwrap_or(cfg.gpu_mux_mode);
                    warn!("PK04(0x15) unavailable; falling back to PCI GPU MUX detection: {fallback:?}");
                    (fallback, vec![fallback])
                }
            };

            let boot_id = read_boot_id();
            if reconcile_gpu_mux_on_boot(&mut cfg, actual_mux, boot_id.as_deref()) {
                config_dirty = true;
            }

            let antidust_probe_ok = hw
                .set_buf_ex(CMD_EXTENDED_PKG, &encode_antidust_status_query())
                .map(|out| out[1] <= 1)
                .unwrap_or(false);
            let support_antidust = ((wmi96 >> 12) & 1) == 1 && antidust_probe_ok;

            if let Some(ref b13) = block13 {
                kb_type_raw = b13.kb_type_raw;
            }
            let keyboard_type = classify_keyboard_type(hid.perkey_path.is_some(), kb_type_raw);
            let support_mux_switch = supported_mux_modes.len() > 1;
            let prime_profile = probe_prime_profile();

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
                support_mux_switch,
                keyboard_type,
                has_lightbar: hid.lightbar_path.is_some() || ((wmi96 >> 11) & 1) == 1,
                has_logo_led: (wmi122 & 1) == 1,
                write_guard_active: hw.write_guard_active,
                write_guard_reason: hw.write_guard_reason.clone(),
                // M3: combine CMD16 bit9 OR real ACPI with battery present (DSDT SCMD 0x79 implements sub28/29)
                support_battery_refresh: ((uwp_flags >> 9) & 1) == 1 || battery.present,
                supported_mux_modes,
                // M1: DSDT SCMD(0x79) sub1 Local2==3 is empty on real Clevo/Colorful hardware
                support_silent_fan: false,
                prime_profile,
            }
        } else {
            mock.capabilities()
        };

        // Ensure battery struct mirrors reconciled fields
        battery.charge_limit_enabled = cfg.battery_charge_limit_enabled;
        battery.charge_start_pct = cfg.battery_charge_start_pct;
        battery.charge_stop_pct = cfg.battery_charge_stop_pct;

        let pending_gpu_mux = cfg.pending_gpu_mux_mode;
        let mut flexikey = FlexikeyEngine::new(cfg.flexikey.clone(), is_mock, launch_tx);
        flexikey.update_state(cfg.flexikey.clone(), cfg.devices.left_win_key_disabled);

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
            pending_gpu_mux,
            current_refresh_hz,
            available_refresh_hz,
            display_session_synced,
            recent_osd_events: Vec::new(),
            antidust_running: false,
            antidust_started_at: None,
            camera_toggle_seq: Arc::new(AtomicU64::new(0)),
            led_anim_active: Arc::new(AtomicBool::new(false)),
            led_anim_notify: Arc::new(Notify::new()),
            led_anim_epoch: std::time::Instant::now(),
            led_anim_last_rgb: None,
            led_anim_last_logo_rgb: None,
            led_anim_paused: false,
            led_anim_idle: false,
            led_last_activity: std::time::Instant::now(),
            led_irq_last: None,
            led_irq_checked: std::time::Instant::now(),
        };

        engine.cfg.keyboard_led.hardware_type = engine.capabilities.keyboard_type;
        engine.tick_telemetry();
        // Restore all persisted hardware state in strict order on daemon startup
        engine.restore_persisted_state("startup");
        engine.cpu_oc.refresh_live();
        if config_dirty {
            engine.persist();
        }
        engine
    }

    pub fn persist(&self) {
        if let Err(e) = save_config(&self.config_path, &self.cfg) {
            warn!("Failed to save config: {e}");
        }
    }

    /// Graceful cleanup on SIGINT/SIGTERM: cancel active battery refresh (restore AC_OFF=0),
    /// persist config, and detach Flexikey worker so caller can join outside Mutex.
    pub fn shutdown_cleanup(&mut self) -> Option<FlexikeyStopHandle> {
        if !matches!(
            self.battery.refresh_stage,
            BatteryRefreshStage::Idle | BatteryRefreshStage::Finished | BatteryRefreshStage::Cancelled
        ) {
            warn!("Daemon shutting down during active battery calibration — restoring AC_OFF=0");
            let _ = self.stop_battery_refresh(false);
        }
        self.led_anim_active.store(false, Ordering::Relaxed);
        self.persist();
        self.flexikey.detach_worker_for_stop()
    }

    /// Re-injects all persisted hardware settings in strict order after boot or S3/S0ix resume (M8/M9/M10).
    /// Returns `PendingRestoreExternal` containing blocking external commands (`rfkill`/`xinput`/`xrandr`)
    /// so async callers (`sleep-resume`) can execute them OUTSIDE `Mutex<ControlCenterEngine>`.
    pub fn restore_persisted_state_deferred(&mut self, reason: &str) -> PendingRestoreExternal {
        info!("Restoring persisted hardware state ({reason})");
        let is_mock = self.acpi.is_none();

        // 1. WMI init & flush stale hotkey byte
        if let Some(ref hw) = self.acpi {
            if let Err(e) = hw.get_int(CMD_INIT_WMI) {
                warn!("Restore WMI init failed: {e}");
            }
            let _ = hw.get_int(CMD_GET_EVENT);
            if reason == "sleep-resume" {
                self.hid.reprobe();
            }
        }

        // 2. Power mode (internal helper: never resets fan or clobbers custom CPU OC)
        let apply_default_cpu_policy = !self.cfg.cpu_custom_applied;
        if let Err(e) = self.apply_power_mode_internal(self.cfg.power_mode, apply_default_cpu_policy, false) {
            warn!("Restore power mode failed: {e}");
        }

        // 3. Fan mode / offset / curves / antidust
        if self.cfg.fan.mode == FanMode::Max {
            self.cfg.fan.mode = FanMode::Auto;
        }
        if self.cfg.fan.mode == FanMode::Silent && !self.capabilities.support_silent_fan {
            self.cfg.fan.mode = FanMode::Auto;
        }
        if self.cfg.fan.mode == FanMode::MaxQ && !self.capabilities.support_maxq {
            self.cfg.fan.mode = FanMode::Auto;
        }
        let saved_fan_mode = self.cfg.fan.mode;
        if saved_fan_mode == FanMode::Custom && self.capabilities.support_custom_fan {
            let curves = self.cfg.fan.curves.clone();
            if let Err(e) = self.set_fan_curves(curves) {
                warn!("Restore custom fan curves failed: {e}");
            }
        } else if let Err(e) = self.set_fan_mode(saved_fan_mode) {
            warn!("Restore fan mode failed: {e}");
        }
        if self.capabilities.support_fan_offset {
            let offset = self.cfg.fan.offset_pct;
            if let Err(e) = self.set_fan_offset(offset) {
                warn!("Restore fan offset failed: {e}");
            }
        }
        if self.capabilities.support_antidust {
            let antidust = self.cfg.fan.antidust.clone();
            if antidust.scheduler_enabled || antidust.run_on_resume {
                if let Err(e) = self.set_antidust_schedule(antidust.clone()) {
                    warn!("Restore antidust schedule failed: {e}");
                }
            }
            if reason == "sleep-resume" && antidust.run_on_resume {
                if let Err(e) = self.run_antidust_now() {
                    warn!("Anti-dust run_on_resume skipped: {e}");
                }
            }
        }

        // 4. Keyboard LED (unconditionally unpause animation first so resume never stays stuck)
        self.led_anim_paused = false;
        let led = self.cfg.keyboard_led.clone();
        if let Err(e) = self.set_keyboard_led(led) {
            warn!("Restore keyboard LED failed: {e}");
        }

        // 5. Battery charge limits — ALWAYS apply, including explicit enabled == false!
        if let Err(e) = self.set_charge_limits(
            self.cfg.battery_charge_limit_enabled,
            self.cfg.battery_charge_mode.clone(),
            self.cfg.battery_charge_start_pct,
            self.cfg.battery_charge_stop_pct,
        ) {
            warn!("Restore battery charge limits failed: {e}");
        }

        // 6. Energy save schedule & power plan (skip EPP overwrite if user applied custom CPU OC)
        if !self.cfg.energy_save_profiles.is_empty() {
            let profiles = self.cfg.energy_save_profiles.clone();
            let active_idx = self.cfg.energy_save_active_profile;
            let running = self.cfg.energy_save_running;
            let locked = self.cfg.energy_save_locked;
            let power_plan = self.cfg.energy_save_power_plan.clone();
            if let Err(e) = self.apply_energy_save_internal(
                running,
                locked,
                active_idx,
                profiles,
                power_plan,
                !self.cfg.cpu_custom_applied,
            ) {
                warn!("Restore energy save config failed: {e}");
            }
        }

        // 7. CPU tuning (restored AFTER power mode & energy save so custom PL1/PL2/Tau/Freq/Turbo/EPP win!)
        if self.cfg.cpu_custom_applied
            || self.cfg.cpu_pl1_w.is_some()
            || self.cfg.cpu_pl2_w.is_some()
            || self.cfg.cpu_tau_s.is_some()
            || self.cfg.cpu_freq_limit_mhz.is_some()
        {
            if self.cfg.cpu_pl1_w.is_some() || self.cfg.cpu_pl2_w.is_some() || self.cfg.cpu_tau_s.is_some() {
                let pl1 = self.cfg.cpu_pl1_w.unwrap_or(self.cpu_oc.state.pl1_w);
                let pl2 = self.cfg.cpu_pl2_w.unwrap_or(self.cpu_oc.state.pl2_w);
                let tau = self.cfg.cpu_tau_s.unwrap_or(self.cpu_oc.state.tau_s);
                if let Err(e) = self.cpu_oc.apply_power_limits(pl1, pl2, tau) {
                    warn!("Restore CPU RAPL limits failed: {e}");
                }
            }
            let freq = self
                .cfg
                .cpu_freq_limit_mhz
                .unwrap_or(self.cpu_oc.state.freq_limit_mhz);
            let turbo = self.cfg.cpu_turbo_enabled;
            let epp = self.cfg.cpu_epp.clone();
            if let Err(e) = self.cpu_oc.apply_turbo_and_freq(turbo, freq, &epp) {
                warn!("Restore CPU freq/turbo/EPP failed: {e}");
            }
        }

        // 8. GPU clock offsets (M9 + m3: use non-blocking NVML fast path under lock; defer nvidia-settings outside lock)
        let mut gpu_oc_fallback: Option<(i32, i32)> = None;
        if self.cfg.gpu_core_offset_mhz != 0 || self.cfg.gpu_vram_offset_mhz != 0 {
            let (c, m) = self
                .gpu_oc
                .clamp_offsets(self.cfg.gpu_core_offset_mhz, self.cfg.gpu_vram_offset_mhz);
            match self.gpu_oc.try_apply_clock_offsets_fast(c, m) {
                Ok(Some(res)) => info!("Restored GPU clock offsets: {}", res.message),
                Ok(None) => {
                    gpu_oc_fallback = Some((c, m));
                }
                Err(e) => {
                    warn!("Restore GPU clock offsets failed: {e}");
                    self.gpu_oc.refresh();
                }
            }
        }

        // 9. Devices: WMI switches & left-Win lock (flexikey); external commands returned to caller
        if let Some(ref hw) = self.acpi {
            if let Err(e) = hw.set_int(CMD_SET_WEBCAM_SW, self.cfg.devices.camera_enabled as u32) {
                warn!("Restore webcam WMI switch failed: {e}");
            }
            if let Err(e) = hw.set_int(CMD_AIRPLANE_HOTKEY, self.cfg.devices.airplane_mode as u32) {
                warn!("Restore airplane hotkey WMI failed: {e}");
            }
            if let Err(e) = hw.set_int(CMD_SET_FLIGHTMODE_SW, self.cfg.devices.airplane_mode as u32) {
                warn!("Restore flightmode WMI switch failed: {e}");
            }
            if let Err(e) = hw.set_int(CMD_SET_TOUCHPAD_SW, self.cfg.devices.touchpad_enabled as u32) {
                warn!("Restore touchpad WMI switch failed: {e}");
            }
        }
        self.flexikey
            .ensure_running(self.cfg.devices.left_win_key_disabled);

        if is_mock && self.cfg.low_refresh_rate_enabled {
            let (hz, _, _) = apply_refresh_rate(true, &self.available_refresh_hz, true);
            self.current_refresh_hz = hz;
        }

        PendingRestoreExternal {
            is_mock,
            camera_enabled: self.cfg.devices.camera_enabled,
            airplane_mode: self.cfg.devices.airplane_mode,
            touchpad_enabled: self.cfg.devices.touchpad_enabled,
            low_refresh_rate_enabled: self.cfg.low_refresh_rate_enabled,
            available_refresh_hz: self.available_refresh_hz.clone(),
            gpu_oc_fallback,
        }
    }

    pub fn apply_restore_external_outcome(&mut self, outcome: RestoreExternalOutcome) {
        if let Some((hz, fresh)) = outcome.refresh_update {
            self.current_refresh_hz = hz;
            if let Some(avail) = fresh {
                self.available_refresh_hz = avail;
            }
        }
        if let Some((c, m)) = outcome.gpu_oc_applied {
            self.gpu_oc.commit_external_clock_offsets(c, m);
        } else if outcome.gpu_oc_failed {
            self.gpu_oc.refresh();
        }
    }

    pub fn restore_persisted_state(&mut self, reason: &str) {
        let ext = self.restore_persisted_state_deferred(reason);
        let outcome = ext.run_blocking();
        self.apply_restore_external_outcome(outcome);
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
                    self.battery.cycle_count_known = true;
                }
                if let Some(mdate) = b7.manufacture_date_str() {
                    self.battery.manufacture_date = Some(mdate);
                }
                if b7.pf_status != 0 {
                    self.battery.verdict = BatteryHealthVerdict::PermanentFailure;
                }
                self.advance_battery_refresh_from_status(b7.battery_status);
            } else if !matches!(
                self.battery.refresh_stage,
                BatteryRefreshStage::Idle
                    | BatteryRefreshStage::Finished
                    | BatteryRefreshStage::Cancelled
            ) {
                // Even if PK07 fails temporarily, still protect against over-discharge via sysfs pct
                self.advance_battery_refresh_from_status(0);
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
        // M3: combine EC status bits with sysfs capacity percentage to prevent over-discharge
        let full_discharge = (bat_status & 0x10) != 0
            || (self.battery.present && self.battery.capacity_pct <= 10);
        let full_charge = (bat_status & 0x20) != 0
            || (self.battery.present
                && (self.battery.capacity_pct >= 99 || self.battery.status.eq_ignore_ascii_case("Full")));

        match self.battery.refresh_stage {
            BatteryRefreshStage::Discharge1 if full_discharge => {
                self.battery.refresh_stage = BatteryRefreshStage::Charge1;
                if let Some(ref hw) = self.acpi {
                    let (c, v) = encode_battery_ac_off(false);
                    if let Err(e) = hw.set_int(c, v) {
                        warn!("Battery refresh Discharge1->Charge1 AC_OFF=0 failed: {e}");
                    }
                }
            }
            BatteryRefreshStage::Charge1 if full_charge => {
                self.battery.refresh_stage = BatteryRefreshStage::Discharge2;
                if let Some(ref hw) = self.acpi {
                    let (c, v) = encode_battery_ac_off(true);
                    if let Err(e) = hw.set_int(c, v) {
                        warn!("Battery refresh Charge1->Discharge2 AC_OFF=1 failed: {e}");
                    }
                }
            }
            BatteryRefreshStage::Discharge2 if full_discharge => {
                self.battery.refresh_stage = BatteryRefreshStage::Charge2;
                if let Some(ref hw) = self.acpi {
                    let (c, v) = encode_battery_ac_off(false);
                    if let Err(e) = hw.set_int(c, v) {
                        warn!("Battery refresh Discharge2->Charge2 AC_OFF=0 failed: {e}");
                    }
                }
            }
            BatteryRefreshStage::Charge2 if full_charge => {
                self.battery.refresh_stage = BatteryRefreshStage::Finished;
                self.cfg.battery_last_refresh_date = Some(Local::now().format("%Y-%m-%d %H:%M").to_string());
                self.battery.last_refresh_date = self.cfg.battery_last_refresh_date.clone();
                self.persist();
                let _ = self.stop_battery_refresh(true);
            }
            _ => {}
        }
    }

    pub fn full_state(&self) -> FullControlCenterState {
        let flex = self.flexikey.snapshot();
        let mut fan = self.cfg.fan.clone();
        fan.antidust.running = self.antidust_running;
        FullControlCenterState {
            capabilities: self.capabilities.clone(),
            telemetry: self.telemetry.clone(),
            power_mode: self.cfg.power_mode,
            gpu_mux_mode: self.cfg.gpu_mux_mode,
            pending_gpu_mux_mode: self.pending_gpu_mux,
            gpu_mux_error: self.cfg.last_gpu_mux_error.clone(),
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

    fn apply_power_mode_internal(
        &mut self,
        mode: PowerMode,
        apply_cpu_policy: bool,
        reset_fan_override: bool,
    ) -> Result<WriteVerifyResult> {
        let (cmd, val) = encode_power_mode(mode, false);
        let (es_cmd, es_val) = encode_energy_star_mode(mode);

        let (verified, message) = if let Some(ref hw) = self.acpi {
            hw.set_int(cmd, val)?;
            if let Err(e) = hw.set_int(es_cmd, es_val) {
                warn!("CMD 79 Energy Star mode sync failed: {e}");
            }
            let label = power_mode_label(mode);
            match sync_linux_platform_profile(mode) {
                Some(true) => (true, format!("性能模式已切换至{label}并经 platform_profile 校验")),
                Some(false) => (false, format!("性能模式指令已下发至 EC（{label}），但 platform_profile 校验未一致")),
                None => (false, format!("性能模式指令已下发至 EC（{label}，系统无 platform_profile 读回接口）")),
            }
        } else {
            self.mock.power_mode = mode;
            let label = power_mode_label(mode);
            (true, format!("性能模式已切换至{label}"))
        };

        if apply_cpu_policy {
            let epp = match mode {
                PowerMode::Performance => "performance",
                PowerMode::Entertainment => "balance_performance",
                PowerMode::Quiet => "balance_power",
                PowerMode::PowerSaving => "power",
            };
            self.cpu_oc.apply_power_mode_policy(mode != PowerMode::PowerSaving, epp);
        }

        if reset_fan_override && self.cfg.fan.mode != FanMode::Custom {
            let (fc, fv) = encode_fan_mode(FanMode::Auto);
            if let Some(ref hw) = self.acpi {
                if let Err(e) = hw.set_int(fc, fv) {
                    warn!("Reset fan mode to Auto during power mode switch failed: {e}");
                }
            } else {
                self.mock.fan_mode = FanMode::Auto;
            }
            self.cfg.fan.mode = FanMode::Auto;
        }

        self.cfg.power_mode = mode;
        let label = power_mode_label(mode);
        Ok(WriteVerifyResult {
            ok: true,
            verified,
            message,
            readback_value: Some(label.into()),
        })
    }

    pub fn set_power_mode(&mut self, mode: PowerMode) -> Result<WriteVerifyResult> {
        let apply_cpu_policy = !self.cfg.cpu_custom_applied;
        let res = self.apply_power_mode_internal(mode, apply_cpu_policy, true)?;
        self.persist();
        Ok(res)
    }

    pub(crate) fn set_gpu_mux_mode_with<F>(
        &mut self,
        mode: GpuMuxMode,
        mut send_pk04: F,
    ) -> Result<WriteVerifyResult>
    where
        F: FnMut(&[u8; 256]) -> Result<()>,
    {
        // B1: Gate against real PK04(0x15) supported modes
        if !self.capabilities.supported_mux_modes.contains(&mode) {
            let supported_labels: Vec<&str> = self
                .capabilities
                .supported_mux_modes
                .iter()
                .map(|m| gpu_mux_label(*m))
                .collect();
            bail!(
                "当前主板固件不支持切换至{}（仅支持：{}）",
                gpu_mux_label(mode),
                supported_labels.join("、")
            );
        }

        let label = gpu_mux_label(mode);

        // MJ-1: If target equals the currently booted mode:
        // - When NO pending switch exists, nothing was written to firmware -> immediate verified:true.
        // - When a pending switch ALREADY exists in firmware (prior PK04(0x16)), we MUST send
        //   PK04(0x16, current) to revert BIOS next-boot state, keep pending=Some(current) for
        //   next-boot reconciliation, and honestly return verified:false!
        if mode == self.cfg.gpu_mux_mode {
            if self.cfg.pending_gpu_mux_mode.is_none() {
                self.pending_gpu_mux = None;
                self.cfg.last_gpu_mux_error = None;
                self.persist();
                return Ok(WriteVerifyResult {
                    ok: true,
                    verified: true,
                    message: format!("当前已处于{label}，无需切换"),
                    readback_value: Some(label.into()),
                });
            }

            let pkg = encode_gpu_mux_block4(mode);
            send_pk04(&pkg)?;
            self.pending_gpu_mux = Some(mode);
            self.cfg.pending_gpu_mux_mode = Some(mode);
            self.cfg.pending_gpu_mux_boot_id = read_boot_id();
            self.cfg.last_gpu_mux_error = None;
            self.persist();
            return Ok(WriteVerifyResult {
                ok: true,
                verified: false,
                message: format!(
                    "已向主板固件下发撤销切换指令（恢复目标为{label}），需重启电脑确认生效"
                ),
                readback_value: Some("需重启确认".into()),
            });
        }

        // B1: Send PK04(0x16) with 1-based BIOS code; NO dead legacy CMD 121 sub 11 fallback!
        let pkg = encode_gpu_mux_block4(mode);
        send_pk04(&pkg)?;

        // CRITICAL (B1): NEVER overwrite `self.cfg.gpu_mux_mode` before reboot!
        // Only persist `pending_gpu_mux_mode` + `boot_id` and clear stale error.
        self.pending_gpu_mux = Some(mode);
        self.cfg.pending_gpu_mux_mode = Some(mode);
        self.cfg.pending_gpu_mux_boot_id = read_boot_id();
        self.cfg.last_gpu_mux_error = None;
        self.persist();

        let mut msg = format!("显卡输出模式切换指令已下发（目标：{label}），请手动重启电脑生效（不会强制重启）");
        if let Some(hint) = prime_conflict_hint(self.capabilities.prime_profile.as_deref(), mode) {
            msg.push_str("。");
            msg.push_str(&hint);
        }

        Ok(WriteVerifyResult {
            ok: true,
            verified: false, // Pre-boot firmware setting; PK04(0x16) returns no confirmation and takes effect on reboot
            message: msg,
            readback_value: Some("需重启生效".into()),
        })
    }

    pub fn set_gpu_mux_mode(&mut self, mode: GpuMuxMode) -> Result<WriteVerifyResult> {
        let has_acpi = self.acpi.is_some();
        if has_acpi {
            let hw = self.acpi.take();
            let res = self.set_gpu_mux_mode_with(mode, |pkg| {
                hw.as_ref()
                    .unwrap()
                    .set_buf_ex(CMD_EXTENDED_PKG, pkg)
                    .map(|_| ())
            });
            self.acpi = hw;
            res
        } else {
            self.set_gpu_mux_mode_with(mode, |_pkg| Ok(()))
        }
    }

    pub fn clear_gpu_mux_error(&mut self) -> WriteVerifyResult {
        self.cfg.last_gpu_mux_error = None;
        self.persist();
        WriteVerifyResult {
            ok: true,
            verified: true,
            message: "已清除显卡模式切换异常提示".into(),
            readback_value: None,
        }
    }

    /// Fast lock-held portion of `set_device_toggles`: executes only EC/WMI writes & config update,
    /// returning `PendingDeviceWork` so all blocking subprocesses (`xinput`, `rfkill`, `camera` USB,
    /// `flexikey` worker join) run OUTSIDE `Mutex<ControlCenterEngine>`.
    pub fn set_device_toggles_prepared(
        &mut self,
        next: DeviceToggles,
    ) -> Result<(WriteVerifyResult, PendingDeviceWork)> {
        let is_mock = self.acpi.is_none();
        let mut work = PendingDeviceWork {
            is_mock,
            airplane_rfkill: None,
            camera_disable_usb: false,
            camera_enable: None,
            touchpad_xinput: None,
            flexikey_stop: None,
        };
        let mut wmi_warns: Vec<&'static str> = Vec::new();

        if next.airplane_mode != self.cfg.devices.airplane_mode {
            work.airplane_rfkill = Some(next.airplane_mode);
            if let Some(ref hw) = self.acpi {
                if let Err(e) = hw.set_int(CMD_AIRPLANE_HOTKEY, next.airplane_mode as u32) {
                    warn!("Airplane hotkey WMI sync failed: {e}");
                    wmi_warns.push("飞行模式快捷键 WMI 同步失败");
                }
                if let Err(e) = hw.set_int(CMD_SET_FLIGHTMODE_SW, next.airplane_mode as u32) {
                    warn!("Flight mode WMI switch failed: {e}");
                    wmi_warns.push("飞行模式 EC 写入失败");
                }
            }
        }

        if next.camera_enabled != self.cfg.devices.camera_enabled {
            let seq = self.camera_toggle_seq.fetch_add(1, Ordering::SeqCst) + 1;
            if next.camera_enabled {
                if let Some(ref hw) = self.acpi {
                    if let Err(e) = hw.set_int(CMD_SET_WEBCAM_SW, 1) {
                        warn!("Webcam WMI power-on failed: {e}");
                        wmi_warns.push("摄像头 EC 供电开启失败");
                    }
                }
                if !is_mock {
                    work.camera_enable = Some(PendingCameraEnable {
                        seq_counter: self.camera_toggle_seq.clone(),
                        expected_seq: seq,
                    });
                }
            } else {
                work.camera_disable_usb = !is_mock;
                if let Some(ref hw) = self.acpi {
                    if let Err(e) = hw.set_int(CMD_SET_WEBCAM_SW, 0) {
                        warn!("Webcam WMI power-off failed: {e}");
                        wmi_warns.push("摄像头 EC 断电写入失败");
                    }
                }
            }
        }

        if next.touchpad_enabled != self.cfg.devices.touchpad_enabled {
            work.touchpad_xinput = Some(next.touchpad_enabled);
            if let Some(ref hw) = self.acpi {
                if let Err(e) = hw.set_int(CMD_SET_TOUCHPAD_SW, next.touchpad_enabled as u32) {
                    warn!("Touchpad WMI switch failed: {e}");
                    wmi_warns.push("触控板 EC 写入失败");
                }
            }
        }

        if next.screen_brightness_pct != self.cfg.devices.screen_brightness_pct && !is_mock {
            if !LinuxMonitor::set_backlight_pct(next.screen_brightness_pct) {
                wmi_warns.push("屏幕背光 sysfs 写入失败");
            }
        }

        if next.left_win_key_disabled != self.cfg.devices.left_win_key_disabled {
            let flex = self.flexikey.snapshot();
            work.flexikey_stop = self
                .flexikey
                .update_state_detached(flex, next.left_win_key_disabled);
        }

        self.cfg.devices = next;
        self.persist();

        let verified = wmi_warns.is_empty();
        let message = if verified {
            "设备快捷开关状态已更新".into()
        } else {
            format!("设备开关已保存，但部分底层同步异常：{}", wmi_warns.join("；"))
        };
        Ok((
            WriteVerifyResult {
                ok: true,
                verified,
                message,
                readback_value: None,
            },
            work,
        ))
    }

    pub fn set_ui_preferences(&mut self, skin_color_idx: u8, language: String) {
        self.cfg.skin_color_idx = skin_color_idx.clamp(1, 10);
        self.cfg.language = language;
        self.persist();
    }

    /* ==================== Module 2: Fan Control & Anti-Dust ==================== */

    pub fn set_fan_mode(&mut self, mode: FanMode) -> Result<WriteVerifyResult> {
        // M1: Reject unsupported Silent / MaxQ modes honestly
        if mode == FanMode::Silent && !self.capabilities.support_silent_fan {
            bail!("当前机型主板固件不支持静音风扇档位（DSDT 对应分支为空）");
        }
        if mode == FanMode::MaxQ && !self.capabilities.support_maxq {
            bail!("当前机型主板固件不支持 Max-Q 风扇档位");
        }
        if mode == FanMode::Custom && !self.capabilities.support_custom_fan {
            bail!("当前机型主板固件不支持自定义风扇曲线");
        }

        let (cmd, val) = encode_fan_mode(mode);
        let is_mock = self.acpi.is_none();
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
            // B3/M1: EC has no fan-mode readback register; only mock is immediately verified
            verified: is_mock,
            message: if is_mock {
                format!("风扇模式已切换为{label}")
            } else {
                format!("风扇模式指令已下发为{label}（主板 EC 无模式读回寄存器）")
            },
            readback_value: Some(label.into()),
        })
    }

    pub fn set_fan_offset(&mut self, offset_pct: u8) -> Result<WriteVerifyResult> {
        if !self.capabilities.support_fan_offset {
            bail!("当前机型不支持风扇转速偏移调节");
        }
        let clamped = offset_pct.min(100);
        let (cmd, val) = encode_fan_offset(clamped);
        let is_mock = self.acpi.is_none();
        if let Some(ref hw) = self.acpi {
            hw.set_int(cmd, val)?;
        } else {
            self.mock.fan_offset = clamped;
        }
        self.cfg.fan.offset_pct = clamped;
        self.persist();
        Ok(WriteVerifyResult {
            ok: true,
            // B3: EC CMD 121 sub 14 has no readback register
            verified: is_mock,
            message: if is_mock {
                format!("风扇转速偏移已设为 +{clamped}%")
            } else {
                format!("风扇转速偏移指令已下发（+{clamped}%，主板 EC 无偏移读回寄存器）")
            },
            readback_value: Some(format!("{clamped}%")),
        })
    }

    pub fn set_fan_curves(&mut self, mut curves: FanCurveSet) -> Result<WriteVerifyResult> {
        if !self.capabilities.support_custom_fan {
            bail!("当前机型主板固件不支持自定义风扇曲线");
        }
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
            bail!(
                "当前风扇负载高于 50%（CPU {}% / GPU {}%），为防止散热异常，此时禁止运行防尘风扇",
                self.telemetry.fan_cpu_duty_pct,
                self.telemetry.fan_gpu1_duty_pct
            );
        }
        let (cmd, val) = encode_antidust_run_now();
        let is_mock = self.acpi.is_none();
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
            verified: is_mock,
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
        let is_mock = self.acpi.is_none();
        if let Some(ref hw) = self.acpi {
            hw.set_int(cmd, val)?;
        }
        self.cfg.fan.antidust = cfg;
        self.persist();
        Ok(WriteVerifyResult {
            ok: true,
            verified: is_mock,
            message: if is_mock {
                "防尘风扇定时清灰配置已保存并生效".into()
            } else {
                "防尘风扇定时清灰指令已下发并保存（EC 无定时读回寄存器）".into()
            },
            readback_value: None,
        })
    }

    /* ==================== Module 3: Keyboard LED & Lightbar ==================== */

    pub fn is_single_zone_wmi(&self) -> bool {
        self.capabilities.keyboard_type == KeyboardHardwareType::WmiSingleZone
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
                        if let Err(e) = hw.set_int(bc, bv) {
                            debug!("Software LED idle blank write failed: {e}");
                        }
                    }
                }
                return;
            }
        }
        if self.led_anim_idle {
            self.led_anim_idle = false;
            self.led_anim_last_rgb = None;
            self.led_anim_last_logo_rgb = None;
            if let Some(ref hw) = self.acpi {
                let (bc, bv) = encode_wmi_kbd_brightness(self.cfg.keyboard_led.brightness);
                if let Err(e) = hw.set_int(bc, bv) {
                    debug!("Software LED idle restore write failed: {e}");
                }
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
        let (main_changed, logo_changed) = decide_led_anim_updates(
            self.led_anim_last_rgb,
            rgb,
            logo,
            self.led_anim_last_logo_rgb,
            logo_rgb,
        );
        if !main_changed && !logo_changed {
            return;
        }
        if let Some(ref hw) = self.acpi {
            if main_changed {
                let wb = RgbColor {
                    r: ((rgb.r as u32 * 180) / 255) as u8,
                    g: rgb.g,
                    b: ((rgb.b as u32 * 200) / 255) as u8,
                };
                let (c, v) = encode_wmi_kbd_zone_color(KBD_ZONE_LEFT, wb, false);
                match hw.set_int(c, v) {
                    Ok(_) => self.led_anim_last_rgb = Some(rgb),
                    Err(e) => debug!("Software LED main-zone frame write failed: {e}"),
                }
            }
            if logo_changed {
                let wl = RgbColor {
                    r: ((logo_rgb.r as u32 * 180) / 255) as u8,
                    g: logo_rgb.g,
                    b: ((logo_rgb.b as u32 * 200) / 255) as u8,
                };
                let (cl, vl) = encode_wmi_kbd_zone_color(KBD_ZONE_LOGO, wl, false);
                match hw.set_int(cl, vl) {
                    Ok(_) => self.led_anim_last_logo_rgb = Some(logo_rgb),
                    Err(e) => debug!("Software LED LOGO frame write failed: {e}"),
                }
            }
        }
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
        let is_single_zone = self.is_single_zone_wmi();
        let soft_anim = self.acpi.is_some()
            && is_single_zone
            && state.enabled
            && state.brightness > 0
            && is_soft_animated_effect(state.effect);

        let mut non_critical_warns: Vec<&'static str> = Vec::new();

        // 1. Apply Per-Key HID (048D:8910) if attached
        let perkey_sent = match self.hid.apply_perkey_state(&state) {
            Ok(sent) => sent,
            Err(e) => {
                warn!("Per-key HID keyboard LED write failed: {e}");
                if self.acpi.is_none() {
                    return Ok(WriteVerifyResult {
                        ok: false,
                        verified: false,
                        message: "逐键 RGB 键盘背光写入失败，请检查 HID 设备状态".into(),
                        readback_value: None,
                    });
                }
                non_critical_warns.push("逐键 RGB 写入失败");
                false
            }
        };

        // 2. Apply Lightbar HID (048D:8297) if attached
        if let Err(e) = self.hid.apply_lightbar_state(&state.lightbar) {
            warn!("Lightbar HID write failed: {e}");
            non_critical_warns.push("灯条写入失败");
        }

        // 3. Apply WMI CMD 103 (0x67) for single-zone / 3-zone keyboards (X15 AT 2022 primary path!)
        if let Some(ref hw) = self.acpi {
            let has_hid_lightbar = self.hid.lightbar_path.is_some();
            match apply_wmi_keyboard_led(
                &state,
                &self.capabilities,
                is_single_zone,
                soft_anim,
                has_hid_lightbar,
                |cmd, val| hw.set_int(cmd, val),
            ) {
                Ok(wmi_warns) => non_critical_warns.extend(wmi_warns),
                Err(step_label) => {
                    let message = if hw.write_guard_active {
                        warn!("Keyboard LED blocked by write guard: {}", hw.write_guard_reason);
                        "硬件写保护已启用，已阻止写入键盘背光".to_string()
                    } else {
                        format!("键盘背光{step_label}写入失败，请检查硬件驱动状态")
                    };
                    return Ok(WriteVerifyResult {
                        ok: false,
                        verified: false,
                        message,
                        readback_value: None,
                    });
                }
            }

            // N4: Sync driver LED class node (`/sys/class/leds/colorful::kbd_backlight`) if present
            let sysfs_led = Path::new("/sys/class/leds/colorful::kbd_backlight");
            if sysfs_led.exists() {
                let max_b: u32 = std::fs::read_to_string(sysfs_led.join("max_brightness"))
                    .ok()
                    .and_then(|s| s.trim().parse().ok())
                    .unwrap_or(4);
                let target_b = if !state.enabled || state.brightness == 0 {
                    0
                } else {
                    ((state.brightness as u32) * max_b) / 4
                };
                let multi_path = sysfs_led.join("multi_intensity");
                if multi_path.exists() {
                    if let Err(e) = std::fs::write(
                        &multi_path,
                        format!("{} {} {}", state.left.r, state.left.g, state.left.b),
                    ) {
                        debug!("sysfs multi_intensity mirror failed: {e}");
                    }
                }
                if let Err(e) = std::fs::write(sysfs_led.join("brightness"), target_b.to_string()) {
                    debug!("sysfs brightness mirror failed: {e}");
                }
            }
        }

        self.led_anim_paused = false;
        self.led_anim_last_rgb = None;
        self.led_anim_last_logo_rgb = None;
        self.led_anim_idle = false;
        self.led_last_activity = std::time::Instant::now();

        self.cfg.keyboard_led = state;
        self.persist();

        self.led_anim_epoch = std::time::Instant::now();
        self.led_anim_active.store(soft_anim, Ordering::Relaxed);
        if soft_anim {
            self.led_anim_notify.notify_one();
        }

        let verified = non_critical_warns.is_empty();
        let message = if !verified {
            format!(
                "键盘背光主区已应用并保存，但部分附加项写入失败：{}",
                non_critical_warns.join("、")
            )
        } else if perkey_sent {
            "逐键 RGB 灯光已应用并保存（开机与唤醒后自动恢复）".into()
        } else {
            "键盘背光设置已应用并保存（开机与唤醒后自动恢复）".into()
        };

        Ok(WriteVerifyResult {
            ok: true,
            verified,
            message,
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
            // M2: Removed dead Block 4 (0x1F) command; use real DSDT CMD 118 (0x06 thresholds + 0x05 switch)
            // and strictly check errors + verify ALL fields via CMD 0x77 readback!
            let val = if enabled {
                0x0600_0000u32 | (start as u32) | ((stop as u32) << 8)
            } else {
                0x0600_645F // default 95/100 when disabled
            };
            hw.set_int(CMD_ENERGY_SAVE, val)?;
            hw.set_int(CMD_ENERGY_SAVE, if enabled { 0x0500_0001 } else { 0x0500_0000 })?;

            match hw.get_int(CMD_READ_FLEXICHARGER) {
                Ok(rb) => {
                    let rb_en = (rb & 1) == 1;
                    let rb_start = ((rb >> 8) & 0xFF) as u8;
                    let rb_stop = ((rb >> 16) & 0xFF) as u8;
                    let all_match = if enabled {
                        rb_en && rb_start == start && rb_stop == stop
                    } else {
                        !rb_en
                    };
                    let rb_label = if rb_en {
                        format!("{rb_start}%–{rb_stop}%")
                    } else {
                        "已关闭".into()
                    };
                    (all_match, Some(rb_label))
                }
                Err(e) => {
                    warn!("FlexiCharger CMD 0x77 readback failed: {e}");
                    (false, None)
                }
            }
        } else {
            self.mock.charge_start = start;
            self.mock.charge_stop = stop;
            (
                true,
                Some(if enabled {
                    format!("{start}%–{stop}%")
                } else {
                    "已关闭".into()
                }),
            )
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
                if verified {
                    format!("电池充电阈值已生效并校验：低于 {start}% 开始充电，达到 {stop}% 停止充电")
                } else {
                    format!("电池充电阈值指令已下发（{start}%–{stop}%），但 EC 读回未完全一致")
                }
            } else if verified {
                "电池充电限制已关闭并校验（将充至 100%）".into()
            } else {
                "关闭电池充电限制指令已下发，但 EC 读回未确认".into()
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
        let is_mock = self.acpi.is_none();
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
            verified: is_mock,
            message: "电池校准已启动（阶段 1：受控放电中，请始终保持电源连接）".into(),
            readback_value: Some("阶段 1 放电中".into()),
        })
    }

    /// Execute the stop-calibration EC command sequence and restore FlexiCharger per `cfg` (MJ-2).
    /// Because `CMD 118 sub 7 = 0` (`encode_battery_flexi_discharge(false)`) executes `FBF1=0; FCMD=0xCB`
    /// in DSDT and disables EC charge protection, we MUST re-apply FlexiCharger thresholds + enable state
    /// afterwards and verify all fields with `CMD 0x77` readback!
    pub(crate) fn execute_stop_battery_refresh_hw<S, G>(
        enabled: bool,
        start_pct: u8,
        stop_pct: u8,
        mut set_int: S,
        mut get_int: G,
    ) -> (bool, Option<String>)
    where
        S: FnMut(u32, u32) -> Result<u32>,
        G: FnMut(u32) -> Result<u32>,
    {
        let (c1, v1) = encode_battery_ac_off(false);
        let (c2, v2) = encode_battery_refresh_flag(false);
        let (c3, v3) = encode_battery_flexi_discharge(false);
        let mut write_ok = true;
        if let Err(e) = set_int(c1, v1) {
            warn!("stop_battery_refresh AC_OFF=0 failed: {e}");
            write_ok = false;
        }
        if let Err(e) = set_int(c2, v2) {
            warn!("stop_battery_refresh refresh_flag=0 failed: {e}");
            write_ok = false;
        }
        if let Err(e) = set_int(c3, v3) {
            warn!("stop_battery_refresh flexi_discharge=0 failed: {e}");
            write_ok = false;
        }

        let start = start_pct.clamp(40, 95);
        let stop = stop_pct.clamp(start.saturating_add(5).min(100), 100);
        let val = if enabled {
            0x0600_0000u32 | (start as u32) | ((stop as u32) << 8)
        } else {
            0x0600_645F
        };
        if let Err(e) = set_int(CMD_ENERGY_SAVE, val) {
            warn!("stop_battery_refresh restore FlexiCharger thresholds failed: {e}");
            write_ok = false;
        }
        if let Err(e) = set_int(
            CMD_ENERGY_SAVE,
            if enabled { 0x0500_0001 } else { 0x0500_0000 },
        ) {
            warn!("stop_battery_refresh restore FlexiCharger enable={enabled} failed: {e}");
            write_ok = false;
        }

        match get_int(CMD_READ_FLEXICHARGER) {
            Ok(rb) => {
                let rb_en = (rb & 1) == 1;
                let rb_start = ((rb >> 8) & 0xFF) as u8;
                let rb_stop = ((rb >> 16) & 0xFF) as u8;
                let matched = if enabled {
                    rb_en && rb_start == start && rb_stop == stop
                } else {
                    !rb_en
                };
                let label = if rb_en {
                    format!("{rb_start}%–{rb_stop}%")
                } else {
                    "已关闭".into()
                };
                (write_ok && matched, Some(label))
            }
            Err(e) => {
                warn!("stop_battery_refresh CMD 0x77 readback failed: {e}");
                (false, None)
            }
        }
    }

    pub fn stop_battery_refresh(&mut self, finished: bool) -> Result<WriteVerifyResult> {
        let (verified, readback_value) = if let Some(ref hw) = self.acpi {
            Self::execute_stop_battery_refresh_hw(
                self.cfg.battery_charge_limit_enabled,
                self.cfg.battery_charge_start_pct,
                self.cfg.battery_charge_stop_pct,
                |c, v| hw.set_int(c, v),
                |c| hw.get_int(c),
            )
        } else {
            self.mock.battery_ac_off = false;
            self.mock.battery_refresh_active = false;
            self.mock.charge_start = self.cfg.battery_charge_start_pct;
            self.mock.charge_stop = self.cfg.battery_charge_stop_pct;
            let label = if self.cfg.battery_charge_limit_enabled {
                format!(
                    "{}%–{}%",
                    self.cfg.battery_charge_start_pct, self.cfg.battery_charge_stop_pct
                )
            } else {
                "已关闭".into()
            };
            (true, Some(label))
        };

        self.battery.refresh_stage = if finished {
            BatteryRefreshStage::Finished
        } else {
            BatteryRefreshStage::Cancelled
        };
        let message = if finished {
            if verified {
                "电池校准已完成，充电保护策略已恢复并校验一致".into()
            } else {
                "电池校准已完成，但 EC 充电保护阈值恢复未校验一致，请检查充电限制设置".into()
            }
        } else if verified {
            "已取消电池校准，充电保护策略已恢复并校验一致".into()
        } else {
            "已取消电池校准，但 EC 充电保护阈值恢复未校验一致，请检查充电限制设置".into()
        };
        Ok(WriteVerifyResult {
            ok: true,
            verified,
            message,
            readback_value,
        })
    }

    /* ==================== Module 5: Energy Save Utility ==================== */

    fn apply_energy_save_internal(
        &mut self,
        running: bool,
        locked: bool,
        active_idx: usize,
        profiles: Vec<EnergySaveProfile>,
        power_plan: String,
        apply_epp: bool,
    ) -> Result<WriteVerifyResult> {
        if profiles.is_empty() {
            bail!("至少需要保留一个节能配置文件");
        }
        let idx = active_idx.min(profiles.len() - 1);
        validate_energy_save_profile(&profiles[idx])?;

        let now = Local::now();
        let dow = now.weekday().num_days_from_sunday() as u8;
        // M4: 4-step sequence (0x01..=0x04 only — never touches 0x05/0x06 FlexiCharger!)
        let cmds = encode_energy_save_sequence(
            &profiles[idx],
            dow,
            now.hour() as u8,
            now.minute() as u8,
            now.second() as u8,
            running,
        );

        let is_mock = self.acpi.is_none();
        if let Some(ref hw) = self.acpi {
            for (c, v) in cmds {
                hw.set_int(c, v)?;
            }
        }

        self.cfg.energy_save_running = running;
        self.cfg.energy_save_locked = locked;
        self.cfg.energy_save_active_profile = idx;
        self.cfg.energy_save_profiles = profiles;
        if apply_epp {
            let epp = match power_plan.as_str() {
                "power_saver" => "power",
                "high_performance" => "performance",
                _ => "balance_performance",
            };
            self.cpu_oc.apply_epp_only(epp);
        }
        self.cfg.energy_save_power_plan = power_plan;

        Ok(WriteVerifyResult {
            ok: true,
            // B3/M4: CMD 118 has no schedule readback register
            verified: is_mock,
            message: if running {
                if is_mock {
                    "避峰节能调度已启用并保存".into()
                } else {
                    "避峰节能调度指令已下发并保存（EC 无调度读回寄存器）".into()
                }
            } else {
                "节能配置已保存（调度已暂停）".into()
            },
            readback_value: None,
        })
    }

    pub fn set_energy_save_config(
        &mut self,
        running: bool,
        locked: bool,
        active_idx: usize,
        profiles: Vec<EnergySaveProfile>,
        power_plan: String,
    ) -> Result<WriteVerifyResult> {
        let apply_epp = !self.cfg.cpu_custom_applied;
        let res = self.apply_energy_save_internal(running, locked, active_idx, profiles, power_plan, apply_epp)?;
        self.persist();
        Ok(res)
    }

    /// Commit refresh rate switch result after `apply_refresh_rate` ran OUTSIDE the global Mutex.
    pub fn commit_low_refresh_rate(
        &mut self,
        enable: bool,
        hz: u32,
        verified: bool,
        probed_avail: Option<Vec<u32>>,
    ) -> WriteVerifyResult {
        self.current_refresh_hz = hz;
        if let Some(avail) = probed_avail {
            if !avail.is_empty() {
                self.available_refresh_hz = avail;
                self.display_session_synced = true;
            }
        }
        self.cfg.low_refresh_rate_enabled = enable;
        self.persist();
        WriteVerifyResult {
            ok: true,
            verified,
            message: if verified {
                format!(
                    "屏幕刷新率已切换至 {hz}Hz（{}）",
                    if enable { "低刷新率省电" } else { "标准高刷新率" }
                )
            } else {
                format!("已记录目标刷新率 {hz}Hz，但当前未检测到可操作的显示会话或切换未校验通过")
            },
            readback_value: Some(format!("{hz}Hz")),
        }
    }

    #[allow(dead_code)]
    pub fn set_low_refresh_rate(&mut self, enable: bool) -> Result<WriteVerifyResult> {
        let is_mock = self.acpi.is_none();
        let (hz, verified, probed_avail) =
            apply_refresh_rate(enable, &self.available_refresh_hz, is_mock);
        Ok(self.commit_low_refresh_rate(enable, hz, verified, probed_avail))
    }

    /* ==================== Module 6: Fn Hotkeys & OSD ==================== */

    pub fn set_fn_osd_config(&mut self, enabled: bool, duration_ms: u32, position: String) {
        self.cfg.fn_osd_enabled = enabled;
        self.cfg.fn_osd_duration_ms = duration_ms.clamp(600, 6000);
        self.cfg.fn_osd_position = position;
        self.persist();
    }

    pub fn handle_raw_fn_event(&mut self, raw_code: u32) -> (OsdEvent, Option<PendingDeviceWork>) {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let mut ev = decode_fn_event(raw_code, now_ms);
        let mut pending_work: Option<PendingDeviceWork> = None;

        // Execute side effects for key Fn events just like Windows FnKey.exe (m4: never swallow errors)
        match ev.event_id {
            129 => {
                // KB brightness down
                let mut led = self.cfg.keyboard_led.clone();
                led.brightness = if led.enabled { led.brightness.saturating_sub(1) } else { 0 };
                led.enabled = led.brightness > 0;
                let b = led.brightness;
                match self.set_keyboard_led(led) {
                    Ok(r) if r.ok => {
                        ev.subtitle = if b == 0 {
                            "已关闭 (0 / 4)".into()
                        } else {
                            format!("当前亮度 {b} / 4")
                        };
                        ev.value_pct = Some(b * 25);
                    }
                    Ok(r) => {
                        warn!("Fn hotkey 129 keyboard LED rejected: {}", r.message);
                        ev.subtitle = format!("操作失败：{}", r.message);
                        ev.value_pct = None;
                    }
                    Err(e) => {
                        warn!("Fn hotkey 129 keyboard LED error: {e}");
                        ev.subtitle = format!("操作失败：{e}");
                        ev.value_pct = None;
                    }
                }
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
                match self.set_keyboard_led(led) {
                    Ok(r) if r.ok => {
                        ev.subtitle = format!("当前亮度 {b} / 4");
                        ev.value_pct = Some(b * 25);
                    }
                    Ok(r) => {
                        warn!("Fn hotkey 130 keyboard LED rejected: {}", r.message);
                        ev.subtitle = format!("操作失败：{}", r.message);
                        ev.value_pct = None;
                    }
                    Err(e) => {
                        warn!("Fn hotkey 130 keyboard LED error: {e}");
                        ev.subtitle = format!("操作失败：{e}");
                        ev.value_pct = None;
                    }
                }
            }
            138 | 158 | 159 => {
                let mut led = self.cfg.keyboard_led.clone();
                led.enabled = !led.enabled;
                if led.enabled && led.brightness == 0 {
                    led.brightness = 4;
                }
                let en = led.enabled;
                let b = led.brightness;
                match self.set_keyboard_led(led) {
                    Ok(r) if r.ok => {
                        ev.subtitle = if en {
                            format!("已开启 (亮度 {b} / 4)")
                        } else {
                            "已关闭".into()
                        };
                    }
                    Ok(r) => {
                        warn!("Fn hotkey {} keyboard LED toggle rejected: {}", ev.event_id, r.message);
                        ev.subtitle = format!("操作失败：{}", r.message);
                    }
                    Err(e) => {
                        warn!("Fn hotkey {} keyboard LED toggle error: {e}", ev.event_id);
                        ev.subtitle = format!("操作失败：{e}");
                    }
                }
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
                match self.set_keyboard_led(led) {
                    Ok(res) if res.ok => {
                        ev.subtitle = format!("静态灯色 #{:02X}{:02X}{:02X}", r, g, b);
                    }
                    Ok(res) => {
                        warn!("Fn hotkey {} RGB cycle rejected: {}", ev.event_id, res.message);
                        ev.subtitle = format!("操作失败：{}", res.message);
                    }
                    Err(e) => {
                        warn!("Fn hotkey {} RGB cycle error: {e}", ev.event_id);
                        ev.subtitle = format!("操作失败：{e}");
                    }
                }
            }
            93 | 252 | 253 => {
                let next_on = !self.cfg.devices.touchpad_enabled;
                let mut dev = self.cfg.devices.clone();
                dev.touchpad_enabled = next_on;
                match self.set_device_toggles_prepared(dev) {
                    Ok((res, work)) => {
                        if !work.is_empty() {
                            pending_work = Some(work);
                        }
                        if res.ok {
                            ev.subtitle = if next_on {
                                "已启用 (Touchpad On)".into()
                            } else {
                                "已禁用 (Touchpad Off)".into()
                            };
                        } else {
                            ev.subtitle = format!("操作失败：{}", res.message);
                        }
                    }
                    Err(e) => {
                        warn!("Fn hotkey {} touchpad toggle error: {e}", ev.event_id);
                        ev.subtitle = format!("操作失败：{e}");
                    }
                }
            }
            246 | 247 => {
                let next_on = !self.cfg.devices.camera_enabled;
                let mut dev = self.cfg.devices.clone();
                dev.camera_enabled = next_on;
                match self.set_device_toggles_prepared(dev) {
                    Ok((res, work)) => {
                        if !work.is_empty() {
                            pending_work = Some(work);
                        }
                        if res.ok {
                            ev.subtitle = if next_on {
                                "已启用 (Camera On)".into()
                            } else {
                                "已禁用 (Camera Off)".into()
                            };
                        } else {
                            ev.subtitle = format!("操作失败：{}", res.message);
                        }
                    }
                    Err(e) => {
                        warn!("Fn hotkey {} camera toggle error: {e}", ev.event_id);
                        ev.subtitle = format!("操作失败：{e}");
                    }
                }
            }
            133 | 134 => {
                let next_on = !self.cfg.devices.airplane_mode;
                let mut dev = self.cfg.devices.clone();
                dev.airplane_mode = next_on;
                match self.set_device_toggles_prepared(dev) {
                    Ok((res, work)) => {
                        if !work.is_empty() {
                            pending_work = Some(work);
                        }
                        if res.ok {
                            ev.subtitle = if next_on {
                                "已开启飞行模式".into()
                            } else {
                                "已关闭飞行模式".into()
                            };
                        } else {
                            ev.subtitle = format!("操作失败：{}", res.message);
                        }
                    }
                    Err(e) => {
                        warn!("Fn hotkey {} airplane toggle error: {e}", ev.event_id);
                        ev.subtitle = format!("操作失败：{e}");
                    }
                }
            }
            123 => {
                // Fn+Backspace Flexikey toggle
                let mut flex = self.flexikey.snapshot();
                flex.enabled = !flex.enabled;
                let en = flex.enabled;
                let (res, stop_h) = self.set_flexikey_state_detached(flex);
                if let Some(h) = stop_h {
                    pending_work = Some(PendingDeviceWork {
                        is_mock: self.acpi.is_none(),
                        airplane_rfkill: None,
                        camera_disable_usb: false,
                        camera_enable: None,
                        touchpad_xinput: None,
                        flexikey_stop: Some(h),
                    });
                }
                if !res.ok {
                    ev.subtitle = format!("操作失败：{}", res.message);
                } else if en && !res.verified {
                    ev.subtitle = "已保存配置，但未挂接键盘输入设备".into();
                } else {
                    ev.subtitle = if en {
                        "已启用 (Flexikey On)".into()
                    } else {
                        "已停用 (Flexikey Off)".into()
                    };
                }
            }
            143 => {
                let (target, ok_sub, ok_pct) = if self.cfg.fan.mode == FanMode::Max {
                    (FanMode::Auto, "已恢复自动温控", None)
                } else {
                    (FanMode::Max, "最大散热模式", Some(100))
                };
                match self.set_fan_mode(target) {
                    Ok(r) if r.ok => {
                        ev.subtitle = ok_sub.into();
                        ev.value_pct = ok_pct;
                    }
                    Ok(r) => {
                        warn!("Fn hotkey 143 fan mode rejected: {}", r.message);
                        ev.subtitle = format!("操作失败：{}", r.message);
                        ev.value_pct = None;
                    }
                    Err(e) => {
                        warn!("Fn hotkey 143 fan mode error: {e}");
                        ev.subtitle = format!("操作失败：{e}");
                        ev.value_pct = None;
                    }
                }
            }
            112 => {
                let next_mode = match self.cfg.power_mode {
                    PowerMode::PowerSaving => PowerMode::Quiet,
                    PowerMode::Quiet => PowerMode::Entertainment,
                    PowerMode::Entertainment => PowerMode::Performance,
                    PowerMode::Performance => PowerMode::PowerSaving,
                };
                ev.title = "性能模式".into();
                match self.set_power_mode(next_mode) {
                    Ok(r) if r.ok => {
                        ev.subtitle = power_mode_label(next_mode).into();
                    }
                    Ok(r) => {
                        warn!("Fn hotkey 112 power mode rejected: {}", r.message);
                        ev.subtitle = format!("操作失败：{}", r.message);
                    }
                    Err(e) => {
                        warn!("Fn hotkey 112 power mode error: {e}");
                        ev.subtitle = format!("操作失败：{e}");
                    }
                }
            }
            58 => match self.set_fan_mode(FanMode::Turbo) {
                Ok(r) if r.ok => {}
                Ok(r) => {
                    warn!("Fn hotkey 58 Turbo fan rejected: {}", r.message);
                    ev.subtitle = format!("操作失败：{}", r.message);
                    ev.value_pct = None;
                }
                Err(e) => {
                    warn!("Fn hotkey 58 Turbo fan error: {e}");
                    ev.subtitle = format!("操作失败：{e}");
                    ev.value_pct = None;
                }
            },
            106 => {
                let target = if self.capabilities.support_maxq {
                    FanMode::MaxQ
                } else if self.capabilities.support_silent_fan {
                    FanMode::Silent
                } else {
                    FanMode::Auto
                };
                match self.set_fan_mode(target) {
                    Ok(r) if r.ok => {
                        ev.subtitle = fan_mode_label(target).into();
                    }
                    Ok(r) => {
                        warn!("Fn hotkey 106 fan mode rejected: {}", r.message);
                        ev.subtitle = format!("操作失败：{}", r.message);
                        ev.value_pct = None;
                    }
                    Err(e) => {
                        warn!("Fn hotkey 106 fan mode error: {e}");
                        ev.subtitle = format!("操作失败：{e}");
                        ev.value_pct = None;
                    }
                }
            }
            107 => match self.set_fan_mode(FanMode::Custom) {
                Ok(r) if r.ok => {}
                Ok(r) => {
                    warn!("Fn hotkey 107 Custom fan rejected: {}", r.message);
                    ev.subtitle = format!("操作失败：{}", r.message);
                }
                Err(e) => {
                    warn!("Fn hotkey 107 Custom fan error: {e}");
                    ev.subtitle = format!("操作失败：{e}");
                }
            },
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
        (ev, pending_work)
    }

    /* ==================== Module 7: Flexikey ==================== */

    pub fn set_flexikey_state_detached(
        &mut self,
        next: FlexikeyState,
    ) -> (WriteVerifyResult, Option<FlexikeyStopHandle>) {
        let stop_handle = self
            .flexikey
            .update_state_detached(next, self.cfg.devices.left_win_key_disabled);
        self.cfg.flexikey = self.flexikey.snapshot();
        self.persist();
        let hook_active = self.flexikey.is_hook_active();
        let enabled = self.cfg.flexikey.enabled;
        let verified = !enabled || hook_active;
        let res = WriteVerifyResult {
            ok: true,
            verified,
            message: if enabled {
                if hook_active {
                    "改键与宏引擎已启用并生效".into()
                } else {
                    "改键与宏配置已保存，但未能挂接键盘输入设备（请检查 /dev/uinput 权限）".into()
                }
            } else {
                "改键与宏配置已保存（引擎已暂停）".into()
            },
            readback_value: None,
        };
        (res, stop_handle)
    }

    #[allow(dead_code)]
    pub fn set_flexikey_state(&mut self, next: FlexikeyState) -> Result<WriteVerifyResult> {
        let (res, stop_handle) = self.set_flexikey_state_detached(next);
        if let Some(h) = stop_handle {
            h.finish();
        }
        Ok(res)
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
        let res_freq = self.cpu_oc.apply_turbo_and_freq(turbo, freq_limit_mhz, &epp)?;

        if core_mv != 0 || cache_mv != 0 || igpu_mv != 0 {
            if self.cpu_oc.state.undervolt_supported || self.acpi.is_none() {
                let _ = self.cpu_oc.apply_voltage_offsets(core_mv, cache_mv, igpu_mv)?;
            }
        }

        self.cfg.cpu_pl1_w = Some(self.cpu_oc.state.pl1_w);
        self.cfg.cpu_pl2_w = Some(self.cpu_oc.state.pl2_w);
        self.cfg.cpu_tau_s = Some(self.cpu_oc.state.tau_s);
        self.cfg.cpu_freq_limit_mhz = Some(self.cpu_oc.state.freq_limit_mhz);
        self.cfg.cpu_turbo_enabled = self.cpu_oc.state.turbo_enabled;
        self.cfg.cpu_epp = self.cpu_oc.state.epp_preference.clone();
        self.cfg.cpu_custom_applied = true;
        self.persist();

        let verified = res_pl.verified && res_freq.verified;
        let ok = res_pl.ok && res_freq.ok;
        let message = if !res_pl.verified {
            res_pl.message
        } else if !res_freq.verified {
            res_freq.message
        } else {
            res_pl.message
        };
        Ok(WriteVerifyResult {
            ok,
            verified,
            message,
            readback_value: res_pl.readback_value,
        })
    }

    /* ==================== Module 9: GPU Overclocking ==================== */

    #[allow(dead_code)]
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

    #[allow(dead_code)]
    pub fn fix_gpu_dynamic_boost(&mut self) -> Result<WriteVerifyResult> {
        self.gpu_oc.fix_nvidia_powerd()
    }
}

#[cfg(test)]
mod tests {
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

    fn temp_cfg_path(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "colorful-ccd-test-{tag}-{}-{}.json",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ))
    }

    fn test_engine_with_acpi(acpi: Option<AcpiIoctlBackend>) -> ControlCenterEngine {
        let cfg_path = temp_cfg_path("acpi");
        let mut eng = ControlCenterEngine::init(cfg_path, true, false);
        if let Some(hw) = acpi {
            eng.capabilities.write_guard_active = hw.write_guard_active;
            eng.capabilities.write_guard_reason = hw.write_guard_reason.clone();
            eng.capabilities.support_silent_fan = false;
            eng.acpi = Some(hw);
        }
        eng
    }

    #[test]
    fn classify_keyboard_type_and_single_zone_capability() {
        assert_eq!(classify_keyboard_type(false, 6), KeyboardHardwareType::WmiSingleZone);
        assert_eq!(classify_keyboard_type(false, 22), KeyboardHardwareType::WmiSingleZone);
        assert_eq!(classify_keyboard_type(false, 3), KeyboardHardwareType::WmiThreeZone);
        assert_eq!(classify_keyboard_type(true, 6), KeyboardHardwareType::HidPerKey8910);

        let mut eng = test_engine_with_acpi(None);
        eng.capabilities.keyboard_type = KeyboardHardwareType::WmiSingleZone;
        assert!(eng.is_single_zone_wmi());
        eng.capabilities.keyboard_type = KeyboardHardwareType::WmiThreeZone;
        assert!(!eng.is_single_zone_wmi());
        eng.capabilities.keyboard_type = KeyboardHardwareType::HidPerKey8910;
        assert!(!eng.is_single_zone_wmi());
        let _ = std::fs::remove_file(&eng.config_path);
    }

    #[test]
    fn logo_updates_independently_when_main_zone_is_black() {
        let black = RgbColor::new(0, 0, 0);
        let logo_a = compute_led_effect_color(LedEffect::Breath, RgbColor::COLORFUL_MAGENTA, 0.1, 6);
        let logo_b = compute_led_effect_color(LedEffect::Breath, RgbColor::COLORFUL_MAGENTA, 0.9, 6);
        assert_ne!(logo_a, logo_b);

        let (main_upd, logo_upd) =
            decide_led_anim_updates(Some(black), black, true, Some(logo_a), logo_b);
        assert!(!main_upd);
        assert!(logo_upd);

        let (main_upd, logo_upd) =
            decide_led_anim_updates(Some(black), black, true, Some(logo_b), logo_b);
        assert!(!main_upd);
        assert!(!logo_upd);

        let (main_upd, logo_upd) =
            decide_led_anim_updates(Some(black), black, false, Some(logo_a), logo_b);
        assert!(!main_upd);
        assert!(!logo_upd);
    }

    #[test]
    fn set_keyboard_led_fails_honestly_under_write_guard() {
        let hw = AcpiIoctlBackend::new_for_test(true, "Unverified chassis; blocked");
        let mut eng = test_engine_with_acpi(Some(hw));
        let original_color = eng.cfg.keyboard_led.left;

        let mut req = eng.cfg.keyboard_led.clone();
        req.enabled = true;
        req.brightness = 4;
        req.effect = LedEffect::Breath;
        req.left = RgbColor::new(255, 0, 0);

        let res = eng.set_keyboard_led(req).expect("should return structured result");
        assert!(!res.ok, "write guard must not report ok:true");
        assert!(!res.verified, "write guard must not report verified:true");
        assert!(res.message.contains("写保护"), "message must be Chinese: {}", res.message);
        assert_eq!(eng.cfg.keyboard_led.left, original_color, "failed write must not overwrite cfg");
        assert!(!eng.led_anim_active.load(Ordering::Relaxed), "failed write must not start animation");
        let _ = std::fs::remove_file(&eng.config_path);
    }

    #[test]
    fn set_keyboard_led_fails_honestly_on_ioctl_error() {
        let hw = AcpiIoctlBackend::new_for_test(false, "");
        let mut eng = test_engine_with_acpi(Some(hw));
        let original_color = eng.cfg.keyboard_led.left;

        let mut req = eng.cfg.keyboard_led.clone();
        req.enabled = true;
        req.brightness = 3;
        req.left = RgbColor::new(10, 200, 30);

        let res = eng.set_keyboard_led(req).expect("should return structured result");
        assert!(!res.ok);
        assert!(!res.verified);
        assert!(res.message.contains("写入失败"), "message must be Chinese: {}", res.message);
        assert_eq!(eng.cfg.keyboard_led.left, original_color);
        let _ = std::fs::remove_file(&eng.config_path);
    }

    #[test]
    fn apply_wmi_keyboard_led_distinguishes_critical_and_non_critical_failures() {
        let mut caps = MockHardware::default().capabilities();
        caps.keyboard_type = KeyboardHardwareType::WmiSingleZone;
        caps.has_logo_led = true;
        let state = KeyboardLedState::default();

        let warns = apply_wmi_keyboard_led(&state, &caps, true, false, false, |_, _| Ok(0))
            .expect("all writes ok");
        assert!(warns.is_empty());

        let warns = apply_wmi_keyboard_led(&state, &caps, true, false, false, |cmd, val| {
            if cmd == CMD_KB_LED && ((val >> 24) as u8) == KBD_ZONE_LOGO {
                bail!("simulated logo write error");
            }
            Ok(0)
        })
        .expect("logo failure should degrade to warning");
        assert_eq!(warns, vec!["LOGO 灯写入失败"]);

        let err = apply_wmi_keyboard_led(&state, &caps, true, false, false, |cmd, val| {
            if cmd == CMD_KB_LED && ((val >> 24) as u8) == KBD_ZONE_LEFT {
                bail!("simulated left zone error");
            }
            Ok(0)
        })
        .unwrap_err();
        assert_eq!(err, "主区颜色");
    }

    #[test]
    fn set_device_toggles_camera_enable_does_not_sleep_and_cancels_on_off() {
        let hw = AcpiIoctlBackend::new_for_test(true, "test guard");
        let mut eng = test_engine_with_acpi(Some(hw));
        eng.cfg.devices.camera_enabled = false;

        let mut next_on = eng.cfg.devices.clone();
        next_on.camera_enabled = true;

        let started = std::time::Instant::now();
        let (res, work) = eng.set_device_toggles_prepared(next_on).expect("toggle on ok");
        let elapsed = started.elapsed();
        assert!(res.ok);
        assert!(
            elapsed < std::time::Duration::from_millis(100),
            "set_device_toggles_prepared must not block 350ms under lock, took {elapsed:?}"
        );
        let pending = work
            .camera_enable
            .expect("non-mock camera enable must return deferred handle");
        assert!(pending.is_still_current());

        eng.acpi = None;
        let mut next_off = eng.cfg.devices.clone();
        next_off.camera_enabled = false;
        let (_, work_off) = eng.set_device_toggles_prepared(next_off).expect("toggle off ok");
        assert!(work_off.camera_enable.is_none());
        assert!(!pending.is_still_current());
        let _ = std::fs::remove_file(&eng.config_path);
    }

    #[test]
    fn gpu_mux_reconciliation_handles_same_boot_success_and_reboot_failure() {
        let mut cfg = PersistedConfig::default();
        cfg.gpu_mux_mode = GpuMuxMode::Discrete;
        cfg.pending_gpu_mux_mode = Some(GpuMuxMode::MsHybrid);
        cfg.pending_gpu_mux_boot_id = Some("boot-A".into());

        // 1. Same boot_id (daemon restarted without machine reboot) -> keep pending, no error
        let dirty = reconcile_gpu_mux_on_boot(&mut cfg, GpuMuxMode::Discrete, Some("boot-A"));
        assert!(!dirty);
        assert_eq!(cfg.pending_gpu_mux_mode, Some(GpuMuxMode::MsHybrid));
        assert_eq!(cfg.last_gpu_mux_error, None);
        assert_eq!(cfg.gpu_mux_mode, GpuMuxMode::Discrete);

        // 2. Different boot_id + actual != target -> clear pending & record clear Chinese error
        let dirty = reconcile_gpu_mux_on_boot(&mut cfg, GpuMuxMode::Discrete, Some("boot-B"));
        assert!(dirty);
        assert_eq!(cfg.pending_gpu_mux_mode, None);
        assert_eq!(cfg.pending_gpu_mux_boot_id, None);
        assert_eq!(cfg.gpu_mux_mode, GpuMuxMode::Discrete);
        assert!(cfg.last_gpu_mux_error.as_deref().unwrap().contains("未生效"));

        // 3. Different boot_id + actual == target -> clear pending & clear error
        cfg.pending_gpu_mux_mode = Some(GpuMuxMode::MsHybrid);
        cfg.pending_gpu_mux_boot_id = Some("boot-B".into());
        let dirty = reconcile_gpu_mux_on_boot(&mut cfg, GpuMuxMode::MsHybrid, Some("boot-C"));
        assert!(dirty);
        assert_eq!(cfg.gpu_mux_mode, GpuMuxMode::MsHybrid);
        assert_eq!(cfg.pending_gpu_mux_mode, None);
        assert_eq!(cfg.last_gpu_mux_error, None);
    }

    #[test]
    fn set_gpu_mux_mode_never_overwrites_active_mode_and_reverts_firmware_on_cancel() {
        let mut eng = test_engine_with_acpi(None);
        eng.cfg.gpu_mux_mode = GpuMuxMode::Discrete;
        eng.capabilities.supported_mux_modes = vec![GpuMuxMode::Discrete, GpuMuxMode::MsHybrid];
        eng.capabilities.prime_profile = Some("on-demand".into());

        // Unsupported Integrated must be rejected
        assert!(eng.set_gpu_mux_mode(GpuMuxMode::Integrated).is_err());

        // 1. No pending switch -> selecting current mode sends NO PK04(0x16) and returns verified:true
        let mut sent_pkgs: Vec<(u8, u8)> = Vec::new();
        let noop_res = eng
            .set_gpu_mux_mode_with(GpuMuxMode::Discrete, |pkg| {
                sent_pkgs.push((pkg[0], pkg[1]));
                Ok(())
            })
            .unwrap();
        assert!(noop_res.ok && noop_res.verified);
        assert!(sent_pkgs.is_empty());

        // 2. Valid switch to MsHybrid sends PK04(0x16, 3), keeps cfg.gpu_mux_mode = Discrete & sets pending
        let res = eng
            .set_gpu_mux_mode_with(GpuMuxMode::MsHybrid, |pkg| {
                sent_pkgs.push((pkg[0], pkg[1]));
                Ok(())
            })
            .unwrap();
        assert!(res.ok && !res.verified);
        assert_eq!(sent_pkgs, vec![(0x16, 3)]);
        assert_eq!(eng.cfg.gpu_mux_mode, GpuMuxMode::Discrete);
        assert_eq!(eng.pending_gpu_mux, Some(GpuMuxMode::MsHybrid));
        assert_eq!(eng.cfg.pending_gpu_mux_mode, Some(GpuMuxMode::MsHybrid));

        // 3. MJ-1: Cancelling back to Discrete while pending exists MUST send PK04(0x16, 2),
        // keep pending = Some(Discrete) for next-boot reconciliation, and return verified:false!
        let revert_res = eng
            .set_gpu_mux_mode_with(GpuMuxMode::Discrete, |pkg| {
                sent_pkgs.push((pkg[0], pkg[1]));
                Ok(())
            })
            .unwrap();
        assert!(revert_res.ok && !revert_res.verified);
        assert_eq!(sent_pkgs, vec![(0x16, 3), (0x16, 2)]);
        assert_eq!(eng.cfg.gpu_mux_mode, GpuMuxMode::Discrete);
        assert_eq!(eng.pending_gpu_mux, Some(GpuMuxMode::Discrete));
        assert_eq!(eng.cfg.pending_gpu_mux_mode, Some(GpuMuxMode::Discrete));

        // 4. Clearing error works
        eng.cfg.last_gpu_mux_error = Some("测试错误".into());
        let clr = eng.clear_gpu_mux_error();
        assert!(clr.ok && clr.verified);
        assert_eq!(eng.cfg.last_gpu_mux_error, None);

        let _ = std::fs::remove_file(&eng.config_path);
    }

    #[test]
    fn stop_battery_refresh_restores_flexicharger_after_sub7_and_verifies_readback() {
        // MJ-2: Verify stop sequence NEVER leaves CMD118 sub7=0 as the final EC state;
        // it must restore FlexiCharger thresholds (0x06) + enable (0x05) and verify CMD 0x77.
        let mut writes: Vec<(u32, u32)> = Vec::new();
        let (verified_ok, rb_ok) = ControlCenterEngine::execute_stop_battery_refresh_hw(
            true,
            70,
            80,
            |c, v| {
                writes.push((c, v));
                Ok(0)
            },
            |c| {
                assert_eq!(c, CMD_READ_FLEXICHARGER);
                // bit0=1 (enabled), byte1=70, byte2=80
                Ok(1u32 | (70u32 << 8) | (80u32 << 16))
            },
        );
        assert!(verified_ok);
        assert_eq!(rb_ok.as_deref(), Some("70%–80%"));
        assert_eq!(writes.len(), 5);
        assert_eq!(writes[2], encode_battery_flexi_discharge(false));
        assert_eq!(writes[3], (CMD_ENERGY_SAVE, 0x0600_0000 | 70 | (80 << 8)));
        assert_eq!(writes[4], (CMD_ENERGY_SAVE, 0x0500_0001));

        // Readback mismatch (e.g. EC left FlexiCharger disabled) -> MUST report verified: false!
        let (verified_bad, rb_bad) = ControlCenterEngine::execute_stop_battery_refresh_hw(
            true,
            70,
            80,
            |_, _| Ok(0),
            |_| Ok(0u32),
        );
        assert!(!verified_bad);
        assert_eq!(rb_bad.as_deref(), Some("已关闭"));

        // Explicit charge_limit_enabled == false -> sends 0x0500_0000 and verifies !rb_en
        let mut writes_off: Vec<(u32, u32)> = Vec::new();
        let (verified_off, rb_off) = ControlCenterEngine::execute_stop_battery_refresh_hw(
            false,
            70,
            80,
            |c, v| {
                writes_off.push((c, v));
                Ok(0)
            },
            |_| Ok(0u32),
        );
        assert!(verified_off);
        assert_eq!(rb_off.as_deref(), Some("已关闭"));
        assert_eq!(writes_off[4], (CMD_ENERGY_SAVE, 0x0500_0000));
    }

    #[test]
    fn fn_hotkey_reports_osd_failure_instead_of_swallowing_hardware_errors() {
        // m4: Under write guard, Fn hotkey 143 (Fan Max) must NOT silently claim success in OSD
        let hw = AcpiIoctlBackend::new_for_test(true, "test write guard");
        let mut eng = test_engine_with_acpi(Some(hw));
        let (ev, _) = eng.handle_raw_fn_event(143);
        assert!(
            ev.subtitle.contains("操作失败"),
            "OSD subtitle must report error on write failure, got: {}",
            ev.subtitle
        );
        assert_eq!(ev.value_pct, None);
        let _ = std::fs::remove_file(&eng.config_path);
    }

    #[test]
    fn unsupported_silent_fan_is_rejected_and_restore_preserves_custom_cpu_and_gpu() {
        let cfg_path = temp_cfg_path("restore");
        let mut eng = ControlCenterEngine::init(cfg_path.clone(), true, false);
        eng.capabilities.support_silent_fan = false;
        assert!(eng.set_fan_mode(FanMode::Silent).is_err());

        // Apply custom CPU OC, GPU OC, Fan offset, disable charge limit, low refresh rate
        let _ = eng.set_fan_offset(35).unwrap();
        let _ = eng
            .apply_cpu_oc(40, 85, 24, true, 3800, "power".into(), 0, 0, 0, true)
            .unwrap();
        let _ = eng.apply_gpu_oc(100, 300, true).unwrap();
        let _ = eng.set_charge_limits(false, "full".into(), 70, 80).unwrap();
        let _ = eng.set_low_refresh_rate(true).unwrap();

        // Reload engine from the persisted config to verify ordered restore (M8/M9/M10)
        let eng2 = ControlCenterEngine::init(cfg_path.clone(), true, false);
        assert_eq!(eng2.mock.fan_offset, 35);
        assert_eq!(eng2.cpu_oc.state.pl1_w, 40);
        assert_eq!(eng2.cpu_oc.state.pl2_w, 85);
        assert_eq!(eng2.cpu_oc.state.freq_limit_mhz, 3800);
        assert_eq!(eng2.cpu_oc.state.epp_preference, "power");
        assert_eq!(eng2.gpu_oc.state.core_offset_mhz, 100);
        assert_eq!(eng2.gpu_oc.state.vram_offset_mhz, 300);
        assert!(!eng2.battery.charge_limit_enabled);
        assert_eq!(eng2.current_refresh_hz, 60);

        let _ = std::fs::remove_file(&cfg_path);
    }
}
