use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub const DBUS_SERVICE_NAME: &str = "com.colorful.ControlCenter";
pub const DBUS_OBJECT_PATH: &str = "/com/colorful/ControlCenter";
pub const DBUS_INTERFACE_NAME: &str = "com.colorful.ControlCenter1";

/* ============================================================================
 * Module 1: Dashboard, Power Modes, GPU MUX, Device Toggles, Capabilities
 * ============================================================================ */

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerMode {
    Quiet = 0,
    PowerSaving = 1,
    Performance = 2,
    Entertainment = 3,
}

impl PowerMode {
    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Quiet,
            1 => Self::PowerSaving,
            2 => Self::Performance,
            _ => Self::Entertainment,
        }
    }

    pub fn as_u8(self) -> u8 {
        self as u8
    }

    pub fn to_platform_profile(self) -> &'static str {
        match self {
            Self::Quiet => "quiet",
            Self::PowerSaving => "low-power",
            Self::Entertainment => "balanced",
            Self::Performance => "performance",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuMuxMode {
    Integrated = 1,
    Discrete = 2,
    MsHybrid = 3,
    Dds = 4,
}

impl GpuMuxMode {
    pub const fn to_bios_code(self) -> u8 {
        self as u8
    }

    pub const fn from_bios_code(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Integrated),
            2 => Some(Self::Discrete),
            3 => Some(Self::MsHybrid),
            4 => Some(Self::Dds),
            _ => None,
        }
    }

    pub const fn try_from_u8(v: u8) -> Option<Self> {
        Self::from_bios_code(v)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceToggles {
    pub touchpad_enabled: bool,
    pub camera_enabled: bool,
    pub airplane_mode: bool,
    pub left_win_key_disabled: bool,
    pub fn_lock_enabled: bool,
    pub win_fn_swapped: bool,
    pub screen_brightness_pct: u8,
}

impl Default for DeviceToggles {
    fn default() -> Self {
        Self {
            touchpad_enabled: true,
            camera_enabled: true,
            airplane_mode: false,
            left_win_key_disabled: false,
            fn_lock_enabled: false,
            win_fn_swapped: false,
            screen_brightness_pct: 80,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardwareCapabilities {
    pub backend_mode: String, // "acpi_dsm", "wmi_wmbb", "mock"
    pub dmi_vendor: String,
    pub dmi_product: String,
    pub dmi_board: String,
    pub dmi_bios_version: String,
    pub cpu_model: String,
    pub gpu_model: String,
    pub fan_count: u8,
    pub support_custom_fan: bool,
    pub support_maxq: bool,
    pub support_fan_offset: bool,
    pub support_antidust: bool,
    pub support_mux_switch: bool,
    pub keyboard_type: KeyboardHardwareType,
    pub has_lightbar: bool,
    pub has_logo_led: bool,
    pub write_guard_active: bool,
    pub write_guard_reason: String,
    #[serde(default)]
    pub support_battery_refresh: bool,
    #[serde(default)]
    pub supported_mux_modes: Vec<GpuMuxMode>,
    #[serde(default)]
    pub support_silent_fan: bool,
    #[serde(default)]
    pub prime_profile: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemTelemetry {
    pub timestamp_ms: u64,
    pub cpu_temp_c: f32,
    pub cpu_ec_temp_c: u8,
    pub cpu_usage_pct: f32,
    pub cpu_freq_mhz: u32,
    pub cpu_power_w: f32,
    pub gpu_temp_c: f32,
    pub gpu_ec_temp_c: u8,
    pub gpu_usage_pct: f32,
    pub gpu_core_mhz: u32,
    pub gpu_vram_mhz: u32,
    pub gpu_power_w: f32,
    pub gpu_vram_used_mb: u32,
    pub gpu_vram_total_mb: u32,
    pub ram_used_mb: u64,
    pub ram_total_mb: u64,
    pub ram_usage_pct: f32,
    pub disk_read_mbs: f32,
    pub disk_write_mbs: f32,
    pub fan_cpu_rpm: u32,
    pub fan_cpu_duty_pct: u8,
    pub fan_gpu1_rpm: u32,
    pub fan_gpu1_duty_pct: u8,
    pub fan_gpu2_rpm: u32,
    pub fan_gpu2_duty_pct: u8,
    pub ac_online: bool,
    pub battery_pct: u8,
    pub total_system_power_w: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WriteVerifyResult {
    pub ok: bool,
    pub verified: bool,
    pub message: String,
    pub readback_value: Option<String>,
}

/* ============================================================================
 * Module 2: Fan Speed Control & Anti-Dust
 * ============================================================================ */

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FanMode {
    Auto = 0,
    Max = 1,
    Silent = 3,
    MaxQ = 5,
    Custom = 6,
    Turbo = 7,
}

impl FanMode {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Max,
            3 => Self::Silent,
            5 => Self::MaxQ,
            6 => Self::Custom,
            7 => Self::Turbo,
            _ => Self::Auto,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FanCurve4 {
    pub t1: u8,
    pub d1: u8,
    pub t2: u8,
    pub d2: u8,
    pub t3: u8,
    pub d3: u8,
    pub t4: u8,
    pub d4: u8,
}

impl Default for FanCurve4 {
    fn default() -> Self {
        Self {
            t1: 40,
            d1: 28,
            t2: 60,
            d2: 48,
            t3: 80,
            d3: 75,
            t4: 100,
            d4: 100,
        }
    }
}

impl FanCurve4 {
    /// Enforce monotonic temperature & duty constraints matching Clevo FanSpeedSetting.exe
    pub fn normalize(&mut self) {
        self.t4 = 100;
        self.d4 = 100;
        self.t1 = self.t1.clamp(30, 60);
        self.d1 = self.d1.clamp(15, 70);
        self.t2 = self.t2.clamp(self.t1 + 5, 85);
        self.t3 = self.t3.clamp(self.t2 + 5, 95);
        self.d2 = self.d2.clamp(self.d1 + 1, 98);
        self.d3 = self.d3.clamp(self.d2 + 1, 99);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FanCurveSet {
    pub cpu: FanCurve4,
    pub gpu1: FanCurve4,
    pub gpu2: FanCurve4,
}

impl Default for FanCurveSet {
    fn default() -> Self {
        Self {
            cpu: FanCurve4::default(),
            gpu1: FanCurve4 {
                t1: 45,
                d1: 30,
                t2: 65,
                d2: 52,
                t3: 80,
                d3: 78,
                t4: 100,
                d4: 100,
            },
            gpu2: FanCurve4::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AntiDustConfig {
    pub running: bool,
    pub scheduler_enabled: bool,
    pub run_on_resume: bool,
    pub day_mask: u8, // bit0=Sun..bit6=Sat, 0x7F/0xFF=everyday
    pub hour: u8,     // 0..23
}

impl Default for AntiDustConfig {
    fn default() -> Self {
        Self {
            running: false,
            scheduler_enabled: false,
            run_on_resume: false,
            day_mask: 0x7F,
            hour: 12,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FanState {
    pub mode: FanMode,
    pub offset_pct: u8, // 0..100
    pub curves: FanCurveSet,
    pub default_curves: FanCurveSet,
    pub antidust: AntiDustConfig,
    pub software_curve_fallback: bool,
}

impl Default for FanState {
    fn default() -> Self {
        let curves = FanCurveSet::default();
        Self {
            mode: FanMode::Auto,
            offset_pct: 0,
            curves: curves.clone(),
            default_curves: curves,
            antidust: AntiDustConfig::default(),
            software_curve_fallback: false,
        }
    }
}

/* ============================================================================
 * Module 3: LED Keyboard & Lightbar
 * ============================================================================ */

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyboardHardwareType {
    WmiSingleZone,
    WmiThreeZone,
    HidPerKey8910,
    WhiteOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RgbColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl RgbColor {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
    pub const COLORFUL_BLUE: Self = Self { r: 0, g: 168, b: 255 };
    pub const COLORFUL_MAGENTA: Self = Self { r: 255, g: 0, b: 210 };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LedEffect {
    Static,
    Breath,
    Cycle,
    Wave,
    Dance,
    Tempo,
    Flash,
    Random,
    Ripple,
    Scan,
    Snake,
    Blink,
    Reactive,
    Meteor,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LightbarState {
    pub enabled: bool,
    pub brightness: u8, // 0..4
    pub speed: u8,      // 1..10
    pub effect: LedEffect,
    pub color: RgbColor,
}

impl Default for LightbarState {
    fn default() -> Self {
        Self {
            enabled: true,
            brightness: 4,
            speed: 5,
            effect: LedEffect::Static,
            color: RgbColor::COLORFUL_BLUE,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LedProfile {
    pub name: String,
    pub effect: LedEffect,
    pub brightness: u8,
    pub speed: u8,
    pub direction: u8,
    pub left: RgbColor,
    pub mid: RgbColor,
    pub right: RgbColor,
    pub logo: RgbColor,
    pub per_key_colors: HashMap<u8, RgbColor>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeyboardLedState {
    pub enabled: bool,
    pub hardware_type: KeyboardHardwareType,
    pub effect: LedEffect,
    pub brightness: u8,         // 0..4
    pub speed: u8,              // 1..10
    pub direction: u8,          // 0=L->R, 1=R->L, 2=U->D, 3=D->U
    pub zone_all_linked: bool,
    pub left: RgbColor,
    pub mid: RgbColor,
    pub right: RgbColor,
    pub logo: RgbColor,
    pub zone_left_enabled: bool,
    pub zone_mid_enabled: bool,
    pub zone_right_enabled: bool,
    pub zone_logo_enabled: bool,
    pub per_key_colors: HashMap<u8, RgbColor>,
    pub sleep_timer_enabled: bool,
    pub sleep_timer_secs: u16,
    pub override_boot_effect: bool,
    pub lightbar: LightbarState,
    pub saved_profiles: Vec<LedProfile>,
}

impl Default for KeyboardLedState {
    fn default() -> Self {
        Self {
            enabled: true,
            hardware_type: KeyboardHardwareType::WmiSingleZone,
            effect: LedEffect::Static,
            brightness: 4,
            speed: 5,
            direction: 0,
            zone_all_linked: true,
            left: RgbColor::COLORFUL_BLUE,
            mid: RgbColor::COLORFUL_BLUE,
            right: RgbColor::COLORFUL_BLUE,
            logo: RgbColor::COLORFUL_MAGENTA,
            zone_left_enabled: true,
            zone_mid_enabled: true,
            zone_right_enabled: true,
            zone_logo_enabled: true,
            per_key_colors: HashMap::new(),
            sleep_timer_enabled: false,
            sleep_timer_secs: 300,
            override_boot_effect: false,
            lightbar: LightbarState::default(),
            saved_profiles: Vec::new(),
        }
    }
}

/* ============================================================================
 * Module 4: Battery Pack Utility & FlexiCharger
 * ============================================================================ */

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatteryRefreshStage {
    Idle,
    Discharge1,
    Charge1,
    Discharge2,
    Charge2,
    AdjustingDischarge,
    Finished,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatteryHealthVerdict {
    Healthy,
    Deteriorated,
    NeedReplacement,
    PermanentFailure,
    NoBattery,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatteryState {
    pub present: bool,
    pub ac_online: bool,
    pub status: String, // "Charging", "Discharging", "Full", "Not charging"
    pub capacity_pct: u8,
    pub health_pct: u8,
    pub design_capacity_mwh: u32,
    pub full_charge_capacity_mwh: u32,
    pub energy_now_mwh: u32,
    pub voltage_mv: u32,
    pub power_w: f32,
    pub cycle_count: u32,
    #[serde(default)]
    pub cycle_count_known: bool,
    #[serde(default)]
    pub manufacture_date: Option<String>,
    pub verdict: BatteryHealthVerdict,
    pub charge_limit_enabled: bool,
    pub charge_mode: String, // "full", "balanced", "stationary", "custom"
    pub charge_start_pct: u8,
    pub charge_stop_pct: u8,
    pub valid_start_steps: Vec<u8>,
    pub valid_stop_steps: Vec<u8>,
    pub refresh_stage: BatteryRefreshStage,
    pub refresh_elapsed_secs: u64,
    pub last_refresh_date: Option<String>,
}

impl Default for BatteryState {
    fn default() -> Self {
        Self {
            present: false,
            ac_online: false,
            status: "Unknown".into(),
            capacity_pct: 0,
            health_pct: 0,
            design_capacity_mwh: 0,
            full_charge_capacity_mwh: 0,
            energy_now_mwh: 0,
            voltage_mv: 0,
            power_w: 0.0,
            cycle_count: 0,
            cycle_count_known: false,
            manufacture_date: None,
            verdict: BatteryHealthVerdict::NoBattery,
            charge_limit_enabled: true,
            charge_mode: "balanced".into(),
            charge_start_pct: 70,
            charge_stop_pct: 80,
            valid_start_steps: vec![40, 50, 60, 70, 80, 95],
            valid_stop_steps: vec![60, 70, 80, 90, 100],
            refresh_stage: BatteryRefreshStage::Idle,
            refresh_elapsed_secs: 0,
            last_refresh_date: None,
        }
    }
}

/* ============================================================================
 * Module 5: Energy Save Utility
 * ============================================================================ */

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnergySaveProfile {
    pub name: String,
    pub everyday: bool,
    pub days_mask: u8, // bit0=Sun..bit6=Sat
    pub schedule1_enabled: bool,
    pub schedule1_start_hour: u8,
    pub schedule1_end_hour: u8,
    pub schedule2_enabled: bool,
    pub schedule2_start_hour: u8,
    pub schedule2_end_hour: u8,
    pub battery_auto: bool,
    pub discharge_limit_pct: u8,
    pub charge_limit_pct: u8,
}

impl Default for EnergySaveProfile {
    fn default() -> Self {
        Self {
            name: "Peak Avoidance".into(),
            everyday: true,
            days_mask: 0x7F,
            schedule1_enabled: false,
            schedule1_start_hour: 9,
            schedule1_end_hour: 12,
            schedule2_enabled: false,
            schedule2_start_hour: 14,
            schedule2_end_hour: 17,
            battery_auto: false,
            discharge_limit_pct: 40,
            charge_limit_pct: 80,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PowerSample {
    pub timestamp_ms: u64,
    pub watts: f32,
    pub ac_online: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnergySaveState {
    pub utility_running: bool,
    pub locked: bool,
    pub active_profile_idx: usize,
    pub profiles: Vec<EnergySaveProfile>,
    pub power_plan: String, // "balanced", "high_performance", "power_saver"
    pub low_refresh_rate_enabled: bool,
    pub current_refresh_rate_hz: u32,
    pub available_refresh_rates_hz: Vec<u32>,
    pub power_history_sec: Vec<PowerSample>,
    pub power_history_min: Vec<PowerSample>,
}

impl Default for EnergySaveState {
    fn default() -> Self {
        Self {
            utility_running: false,
            locked: false,
            active_profile_idx: 0,
            profiles: vec![EnergySaveProfile::default()],
            power_plan: "balanced".into(),
            low_refresh_rate_enabled: false,
            current_refresh_rate_hz: 144,
            available_refresh_rates_hz: vec![60, 144],
            power_history_sec: Vec::new(),
            power_history_min: Vec::new(),
        }
    }
}

/* ============================================================================
 * Module 6: Fn Hotkeys & OSD
 * ============================================================================ */

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OsdEvent {
    pub timestamp_ms: u64,
    pub event_id: u8,
    pub event_data: u8,
    pub icon: String,
    pub title: String,
    pub subtitle: String,
    pub value_pct: Option<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FnOsdState {
    pub osd_enabled: bool,
    pub osd_duration_ms: u32,
    pub osd_position: String, // "bottom_center", "top_right", "center"
    pub recent_events: Vec<OsdEvent>,
}

impl Default for FnOsdState {
    fn default() -> Self {
        Self {
            osd_enabled: true,
            osd_duration_ms: 1800,
            osd_position: "bottom_center".into(),
            recent_events: Vec::new(),
        }
    }
}

/* ============================================================================
 * Module 7: Flexikey Macro & Remapper + Keystroke Heatmap
 * ============================================================================ */

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MacroStep {
    pub key: String,
    pub is_press: bool,
    pub delay_ms: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum KeyAction {
    RemapKey { target_key: String },
    TextMacro { text: String },
    RecordedMacro { steps: Vec<MacroStep>, enable_delay: bool },
    LaunchApp { command: String },
    Disable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeyBinding {
    pub trigger_key: String, // e.g. "KEY_F1", "BTN_SIDE"
    pub is_mouse: bool,
    pub action: KeyAction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlexikeyProfile {
    pub name: String,
    pub bindings: Vec<KeyBinding>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlexikeyState {
    pub enabled: bool,
    pub keyboard_hook_active: bool,
    pub mouse_hook_active: bool,
    pub active_profile_idx: usize,
    pub profiles: Vec<FlexikeyProfile>, // max 12 profiles
    pub heatmap_enabled: bool,
    pub heatmap: HashMap<String, u64>,
    pub emergency_chord: String,
}

impl Default for FlexikeyState {
    fn default() -> Self {
        Self {
            enabled: false,
            keyboard_hook_active: false,
            mouse_hook_active: false,
            active_profile_idx: 0,
            profiles: vec![FlexikeyProfile {
                name: "Default Gaming".into(),
                bindings: Vec::new(),
            }],
            heatmap_enabled: true,
            heatmap: HashMap::new(),
            emergency_chord: "Ctrl+Alt+Shift+Backspace".into(),
        }
    }
}

/* ============================================================================
 * Module 8: CPU Overclocking & Power / Voltage Control
 * ============================================================================ */

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CpuOcState {
    pub vendor: String, // "Intel" / "AMD"
    pub model_name: String,
    pub cores: u32,
    pub threads: u32,
    pub pl1_w: u32,
    pub pl2_w: u32,
    pub tau_s: u32,
    pub pl1_min_w: u32,
    pub pl1_max_w: u32,
    pub pl2_min_w: u32,
    pub pl2_max_w: u32,
    pub rapl_writable: bool,
    pub core_voltage_offset_mv: i32,
    pub cache_voltage_offset_mv: i32,
    pub igpu_voltage_offset_mv: i32,
    pub voltage_offset_min_mv: i32,
    pub voltage_offset_max_mv: i32,
    pub undervolt_supported: bool,
    pub undervolt_lock_reason: String,
    pub turbo_enabled: bool,
    pub freq_limit_mhz: u32,
    pub freq_min_mhz: u32,
    pub freq_max_mhz: u32,
    pub epp_preference: String,
    pub risk_acknowledged: bool,
}

impl Default for CpuOcState {
    fn default() -> Self {
        Self {
            vendor: "Intel".into(),
            model_name: "12th Gen Intel(R) Core(TM) i5-12500H".into(),
            cores: 12,
            threads: 16,
            pl1_w: 45,
            pl2_w: 95,
            tau_s: 28,
            pl1_min_w: 15,
            pl1_max_w: 95,
            pl2_min_w: 25,
            pl2_max_w: 115,
            rapl_writable: true,
            core_voltage_offset_mv: 0,
            cache_voltage_offset_mv: 0,
            igpu_voltage_offset_mv: 0,
            voltage_offset_min_mv: -150,
            voltage_offset_max_mv: 50,
            undervolt_supported: false,
            undervolt_lock_reason: "12th Gen Intel H-series locks MSR 0x150 unless unlocked in BIOS".into(),
            turbo_enabled: true,
            freq_limit_mhz: 4500,
            freq_min_mhz: 400,
            freq_max_mhz: 4500,
            epp_preference: "balance_performance".into(),
            risk_acknowledged: false,
        }
    }
}

/* ============================================================================
 * Module 9: GPU Overclocking & Monitoring
 * ============================================================================ */

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GpuOcState {
    pub detected: bool,
    pub gpu_name: String,
    pub driver_version: String,
    pub vbios_version: String,
    pub pstate: String,
    pub core_clock_mhz: u32,
    pub vram_clock_mhz: u32,
    pub base_clock_mhz: u32,
    pub boost_clock_mhz: u32,
    pub temp_c: u32,
    pub max_temp_c: u32,
    pub util_pct: u32,
    pub power_w: f32,
    pub default_power_limit_w: f32,
    pub current_power_limit_w: f32,
    pub max_power_limit_w: f32,
    pub core_offset_mhz: i32,
    pub vram_offset_mhz: i32,
    pub core_offset_min_mhz: i32,
    pub core_offset_max_mhz: i32,
    pub vram_offset_min_mhz: i32,
    pub vram_offset_max_mhz: i32,
    pub oc_supported: bool,
    pub oc_backend: String, // "nvml", "nvidia-settings", "mock", "unavailable"
    pub dynamic_boost_supported: bool,
    pub nvidia_powerd_active: bool,
    pub nvidia_dbus_installed: bool,
    pub risk_acknowledged: bool,
}

impl Default for GpuOcState {
    fn default() -> Self {
        Self {
            detected: false,
            gpu_name: String::new(),
            driver_version: String::new(),
            vbios_version: String::new(),
            pstate: String::new(),
            core_clock_mhz: 0,
            vram_clock_mhz: 0,
            base_clock_mhz: 0,
            boost_clock_mhz: 0,
            temp_c: 0,
            max_temp_c: 0,
            util_pct: 0,
            power_w: 0.0,
            default_power_limit_w: 0.0,
            current_power_limit_w: 0.0,
            max_power_limit_w: 0.0,
            core_offset_mhz: 0,
            vram_offset_mhz: 0,
            core_offset_min_mhz: -200,
            core_offset_max_mhz: 200,
            vram_offset_min_mhz: -500,
            vram_offset_max_mhz: 1000,
            oc_supported: false,
            oc_backend: "unavailable".into(),
            dynamic_boost_supported: false,
            nvidia_powerd_active: false,
            nvidia_dbus_installed: false,
            risk_acknowledged: false,
        }
    }
}

/* ============================================================================
 * Aggregated Full Snapshot (Single D-Bus/IPC Hydration Object)
 * ============================================================================ */

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FullControlCenterState {
    pub capabilities: HardwareCapabilities,
    pub telemetry: SystemTelemetry,
    pub power_mode: PowerMode,
    pub gpu_mux_mode: GpuMuxMode,
    pub pending_gpu_mux_mode: Option<GpuMuxMode>,
    #[serde(default)]
    pub gpu_mux_error: Option<String>,
    pub skin_color_idx: u8, // 1..10 matching oem.ini CustomSkinColor
    pub language: String,   // "zh-CN" | "en-US"
    pub devices: DeviceToggles,
    pub fan: FanState,
    pub keyboard_led: KeyboardLedState,
    pub battery: BatteryState,
    pub energy_save: EnergySaveState,
    pub fn_osd: FnOsdState,
    pub flexikey: FlexikeyState,
    pub cpu_oc: CpuOcState,
    pub gpu_oc: GpuOcState,
}
