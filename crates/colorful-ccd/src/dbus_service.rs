//! System D-Bus service (`com.colorful.ControlCenter` / `/com/colorful/ControlCenter`)
//! exposing all 9 Colorful Control Center modules as JSON-RPC methods plus real-time `OsdTriggered` signal.

use crate::backend::ControlCenterEngine;
use cc_protocol::types::*;
use std::sync::Arc;
use tokio::sync::Mutex;
use zbus::{fdo, interface, object_server::SignalEmitter};

pub struct ControlCenterDbus {
    pub engine: Arc<Mutex<ControlCenterEngine>>,
}

fn to_dbus_err(e: impl std::fmt::Display) -> fdo::Error {
    fdo::Error::Failed(e.to_string())
}

#[interface(name = "com.colorful.ControlCenter1")]
impl ControlCenterDbus {
    async fn get_full_state(&self) -> fdo::Result<String> {
        let eng = self.engine.lock().await;
        serde_json::to_string(&eng.full_state()).map_err(to_dbus_err)
    }

    async fn get_telemetry(&self) -> fdo::Result<String> {
        let eng = self.engine.lock().await;
        serde_json::to_string(&eng.telemetry).map_err(to_dbus_err)
    }

    /* Module 1: Power Mode, GPU MUX, Device Toggles, UI Skin */
    async fn set_power_mode(&self, mode_u8: u8) -> fdo::Result<String> {
        let mut eng = self.engine.lock().await;
        let res = eng.set_power_mode(PowerMode::from_u8(mode_u8)).map_err(to_dbus_err)?;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    async fn set_gpu_mux_mode(&self, mode_u8: u8) -> fdo::Result<String> {
        let mut eng = self.engine.lock().await;
        let res = eng.set_gpu_mux_mode(GpuMuxMode::from_u8(mode_u8)).map_err(to_dbus_err)?;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    async fn set_device_toggles(&self, json: String) -> fdo::Result<String> {
        let toggles: DeviceToggles = serde_json::from_str(&json).map_err(to_dbus_err)?;
        let mut eng = self.engine.lock().await;
        let res = eng.set_device_toggles(toggles).map_err(to_dbus_err)?;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    async fn set_ui_preferences(&self, skin_color_idx: u8, language: String) -> fdo::Result<bool> {
        let mut eng = self.engine.lock().await;
        eng.set_ui_preferences(skin_color_idx, language);
        Ok(true)
    }

    /* Module 2: Fan Control & Anti-Dust */
    async fn set_fan_mode(&self, mode_u8: u8) -> fdo::Result<String> {
        let mut eng = self.engine.lock().await;
        let res = eng.set_fan_mode(FanMode::from_u8(mode_u8)).map_err(to_dbus_err)?;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    async fn set_fan_offset(&self, offset_pct: u8) -> fdo::Result<String> {
        let mut eng = self.engine.lock().await;
        let res = eng.set_fan_offset(offset_pct).map_err(to_dbus_err)?;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    async fn set_fan_curves(&self, curves_json: String) -> fdo::Result<String> {
        let curves: FanCurveSet = serde_json::from_str(&curves_json).map_err(to_dbus_err)?;
        let mut eng = self.engine.lock().await;
        let res = eng.set_fan_curves(curves).map_err(to_dbus_err)?;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    async fn run_antidust_now(&self) -> fdo::Result<String> {
        let mut eng = self.engine.lock().await;
        let res = eng.run_antidust_now().map_err(to_dbus_err)?;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    async fn set_antidust_schedule(&self, cfg_json: String) -> fdo::Result<String> {
        let cfg: AntiDustConfig = serde_json::from_str(&cfg_json).map_err(to_dbus_err)?;
        let mut eng = self.engine.lock().await;
        let res = eng.set_antidust_schedule(cfg).map_err(to_dbus_err)?;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    /* Module 3: Keyboard LED & Lightbar */
    async fn set_keyboard_led(&self, state_json: String) -> fdo::Result<String> {
        let state: KeyboardLedState = serde_json::from_str(&state_json).map_err(to_dbus_err)?;
        let mut eng = self.engine.lock().await;
        let res = eng.set_keyboard_led(state).map_err(to_dbus_err)?;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    /* Module 4: Battery Utility & FlexiCharger */
    async fn set_charge_limits(
        &self,
        enabled: bool,
        mode: String,
        start_pct: u8,
        stop_pct: u8,
    ) -> fdo::Result<String> {
        let mut eng = self.engine.lock().await;
        let res = eng
            .set_charge_limits(enabled, mode, start_pct, stop_pct)
            .map_err(to_dbus_err)?;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    async fn start_battery_refresh(&self) -> fdo::Result<String> {
        let mut eng = self.engine.lock().await;
        let res = eng.start_battery_refresh().map_err(to_dbus_err)?;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    async fn stop_battery_refresh(&self) -> fdo::Result<String> {
        let mut eng = self.engine.lock().await;
        let res = eng.stop_battery_refresh(false).map_err(to_dbus_err)?;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    /* Module 5: Energy Save Utility */
    async fn set_energy_save_config(
        &self,
        running: bool,
        locked: bool,
        active_idx: u32,
        profiles_json: String,
        power_plan: String,
    ) -> fdo::Result<String> {
        let profiles: Vec<EnergySaveProfile> = serde_json::from_str(&profiles_json).map_err(to_dbus_err)?;
        let mut eng = self.engine.lock().await;
        let res = eng
            .set_energy_save_config(running, locked, active_idx as usize, profiles, power_plan)
            .map_err(to_dbus_err)?;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    async fn set_low_refresh_rate(&self, enable: bool) -> fdo::Result<String> {
        let mut eng = self.engine.lock().await;
        let res = eng.set_low_refresh_rate(enable).map_err(to_dbus_err)?;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    /* Module 6: Fn Hotkeys & OSD */
    async fn set_fn_osd_config(&self, enabled: bool, duration_ms: u32, position: String) -> fdo::Result<bool> {
        let mut eng = self.engine.lock().await;
        eng.set_fn_osd_config(enabled, duration_ms, position);
        Ok(true)
    }

    async fn trigger_test_fn_event(
        &self,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        raw_code: u32,
    ) -> fdo::Result<String> {
        let ev = {
            let mut eng = self.engine.lock().await;
            eng.handle_raw_fn_event(raw_code)
        };
        let json = serde_json::to_string(&ev).map_err(to_dbus_err)?;
        let _ = Self::osd_triggered(&emitter, &json).await;
        Ok(json)
    }

    /* Module 7: Flexikey */
    async fn set_flexikey_state(&self, state_json: String) -> fdo::Result<String> {
        let state: FlexikeyState = serde_json::from_str(&state_json).map_err(to_dbus_err)?;
        let mut eng = self.engine.lock().await;
        let res = eng.set_flexikey_state(state).map_err(to_dbus_err)?;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    async fn clear_flexikey_heatmap(&self) -> fdo::Result<bool> {
        let mut eng = self.engine.lock().await;
        eng.clear_flexikey_heatmap();
        Ok(true)
    }

    async fn simulate_flexikey_hit(&self, key_name: String) -> fdo::Result<bool> {
        let eng = self.engine.lock().await;
        eng.flexikey.simulate_keypress_for_test(&key_name);
        Ok(true)
    }

    /* Module 8: CPU Overclocking */
    async fn apply_cpu_oc(&self, req_json: String) -> fdo::Result<String> {
        #[derive(serde::Deserialize)]
        struct CpuOcReq {
            pl1_w: u32,
            pl2_w: u32,
            tau_s: u32,
            turbo_enabled: bool,
            freq_limit_mhz: u32,
            epp_preference: String,
            core_voltage_offset_mv: i32,
            cache_voltage_offset_mv: i32,
            igpu_voltage_offset_mv: i32,
            risk_acknowledged: bool,
        }
        let r: CpuOcReq = serde_json::from_str(&req_json).map_err(to_dbus_err)?;
        let mut eng = self.engine.lock().await;
        let res = eng
            .apply_cpu_oc(
                r.pl1_w,
                r.pl2_w,
                r.tau_s,
                r.turbo_enabled,
                r.freq_limit_mhz,
                r.epp_preference,
                r.core_voltage_offset_mv,
                r.cache_voltage_offset_mv,
                r.igpu_voltage_offset_mv,
                r.risk_acknowledged,
            )
            .map_err(to_dbus_err)?;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    /* Module 9: GPU Overclocking */
    async fn apply_gpu_oc(
        &self,
        core_offset_mhz: i32,
        vram_offset_mhz: i32,
        risk_acknowledged: bool,
    ) -> fdo::Result<String> {
        let mut eng = self.engine.lock().await;
        let res = eng
            .apply_gpu_oc(core_offset_mhz, vram_offset_mhz, risk_acknowledged)
            .map_err(to_dbus_err)?;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    async fn fix_gpu_dynamic_boost(&self) -> fdo::Result<String> {
        let mut eng = self.engine.lock().await;
        let res = eng.fix_gpu_dynamic_boost().map_err(to_dbus_err)?;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    /* Signal: Hardware Fn Hotkey OSD Notification */
    #[zbus(signal)]
    pub async fn osd_triggered(emitter: &SignalEmitter<'_>, osd_json: &str) -> zbus::Result<()>;
}
