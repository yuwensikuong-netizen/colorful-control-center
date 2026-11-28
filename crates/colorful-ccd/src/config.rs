use cc_protocol::*;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tracing::{info, warn};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedConfig {
    pub power_mode: PowerMode,
    pub gpu_mux_mode: GpuMuxMode,
    #[serde(default)]
    pub pending_gpu_mux_mode: Option<GpuMuxMode>,
    #[serde(default)]
    pub pending_gpu_mux_boot_id: Option<String>,
    #[serde(default)]
    pub last_gpu_mux_error: Option<String>,
    pub skin_color_idx: u8,
    pub language: String,
    pub devices: DeviceToggles,
    pub fan: FanState,
    pub keyboard_led: KeyboardLedState,
    pub battery_charge_limit_enabled: bool,
    pub battery_charge_mode: String,
    pub battery_charge_start_pct: u8,
    pub battery_charge_stop_pct: u8,
    pub battery_last_refresh_date: Option<String>,
    pub energy_save_profiles: Vec<EnergySaveProfile>,
    pub energy_save_active_profile: usize,
    pub energy_save_running: bool,
    pub energy_save_locked: bool,
    pub energy_save_power_plan: String,
    pub low_refresh_rate_enabled: bool,
    pub fn_osd_enabled: bool,
    pub fn_osd_duration_ms: u32,
    pub fn_osd_position: String,
    pub flexikey: FlexikeyState,
    pub cpu_pl1_w: Option<u32>,
    pub cpu_pl2_w: Option<u32>,
    pub cpu_tau_s: Option<u32>,
    #[serde(default)]
    pub cpu_freq_limit_mhz: Option<u32>,
    #[serde(default)]
    pub cpu_custom_applied: bool,
    pub cpu_turbo_enabled: bool,
    pub cpu_epp: String,
    pub cpu_risk_acknowledged: bool,
    pub gpu_core_offset_mhz: i32,
    pub gpu_vram_offset_mhz: i32,
    pub gpu_risk_acknowledged: bool,
}

impl Default for PersistedConfig {
    fn default() -> Self {
        Self {
            power_mode: PowerMode::Entertainment,
            gpu_mux_mode: GpuMuxMode::MsHybrid,
            pending_gpu_mux_mode: None,
            pending_gpu_mux_boot_id: None,
            last_gpu_mux_error: None,
            skin_color_idx: 2, // Default Colorful Magenta/Blue from oem.ini
            language: "zh-CN".into(),
            devices: DeviceToggles::default(),
            fan: FanState::default(),
            keyboard_led: KeyboardLedState::default(),
            battery_charge_limit_enabled: true,
            battery_charge_mode: "balanced".into(),
            battery_charge_start_pct: 70,
            battery_charge_stop_pct: 80,
            battery_last_refresh_date: None,
            energy_save_profiles: vec![EnergySaveProfile::default()],
            energy_save_active_profile: 0,
            energy_save_running: false,
            energy_save_locked: false,
            energy_save_power_plan: "balanced".into(),
            low_refresh_rate_enabled: false,
            fn_osd_enabled: true,
            fn_osd_duration_ms: 1800,
            fn_osd_position: "bottom_center".into(),
            flexikey: FlexikeyState::default(),
            cpu_pl1_w: None,
            cpu_pl2_w: None,
            cpu_tau_s: None,
            cpu_freq_limit_mhz: None,
            cpu_custom_applied: false,
            cpu_turbo_enabled: true,
            cpu_epp: "balance_performance".into(),
            cpu_risk_acknowledged: false,
            gpu_core_offset_mhz: 0,
            gpu_vram_offset_mhz: 0,
            gpu_risk_acknowledged: false,
        }
    }
}

pub fn default_config_path() -> PathBuf {
    if unsafe { libc::geteuid() } == 0 {
        PathBuf::from("/etc/colorful-cc/config.json")
    } else if let Ok(home) = std::env::var("HOME") {
        PathBuf::from(home).join(".config/colorful-cc/config.json")
    } else {
        PathBuf::from("/tmp/colorful-cc-config.json")
    }
}

pub fn load_config(path: &Path) -> PersistedConfig {
    match std::fs::read_to_string(path) {
        Ok(content) => match serde_json::from_str::<PersistedConfig>(&content) {
            Ok(cfg) => {
                info!("Loaded config from {}", path.display());
                cfg
            }
            Err(e) => {
                warn!("Invalid config at {}: {e}; using defaults", path.display());
                PersistedConfig::default()
            }
        },
        Err(_) => PersistedConfig::default(),
    }
}

pub fn save_config(path: &Path, cfg: &PersistedConfig) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    let json = serde_json::to_string_pretty(cfg)?;
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_v112_config_deserializes_cleanly_with_defaults() {
        // Legacy JSON missing v1.2.0 fields (pending_gpu_mux_mode, boot_id, error, cpu_freq_limit_mhz, cpu_custom_applied)
        let mut v = serde_json::to_value(PersistedConfig::default()).unwrap();
        let obj = v.as_object_mut().unwrap();
        obj.remove("pending_gpu_mux_mode");
        obj.remove("pending_gpu_mux_boot_id");
        obj.remove("last_gpu_mux_error");
        obj.remove("cpu_freq_limit_mhz");
        obj.remove("cpu_custom_applied");
        obj.insert("gpu_mux_mode".into(), serde_json::json!("discrete"));

        let parsed: PersistedConfig = serde_json::from_value(v).expect("legacy config must deserialize");
        assert_eq!(parsed.gpu_mux_mode, GpuMuxMode::Discrete);
        assert_eq!(parsed.pending_gpu_mux_mode, None);
        assert_eq!(parsed.pending_gpu_mux_boot_id, None);
        assert_eq!(parsed.last_gpu_mux_error, None);
        assert_eq!(parsed.cpu_freq_limit_mhz, None);
        assert!(!parsed.cpu_custom_applied);
    }
}
