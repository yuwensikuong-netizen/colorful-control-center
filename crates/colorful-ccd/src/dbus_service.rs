//! System D-Bus service (`com.colorful.ControlCenter` / `/com/colorful/ControlCenter`)
//! exposing all 9 Colorful Control Center modules as JSON-RPC methods plus real-time signals:
//! `OsdTriggered`, `StateChanged`, and `LaunchAppRequested`.
//!
//! Security (B2): On System D-Bus (`enforce_polkit = true`), EVERY write method verifies the caller
//! via `org.freedesktop.DBus.GetConnectionUnixUser` (root uid==0 allowed) + fail-closed
//! `org.freedesktop.PolicyKit1.Authority.CheckAuthorization`.
//! Concurrency (M11): Slow external processes (`xrandr`, `xinput`, `rfkill`, `nvidia-settings`,
//! `systemctl`, and Flexikey thread `join`) always run OUTSIDE `Mutex<ControlCenterEngine>`.

use crate::backend::energy_save::apply_refresh_rate;
use crate::backend::gpu_oc::{apply_gpu_oc_nvidia_settings, fix_nvidia_powerd_blocking};
use crate::backend::ControlCenterEngine;
use cc_protocol::types::*;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::Mutex;
use tracing::warn;
use zbus::message::Header;
use zbus::zvariant::Value;
use zbus::{fdo, interface, object_server::SignalEmitter, Connection};

pub const ACTION_MANAGE: &str = "com.colorful.controlcenter.manage";
pub const ACTION_OVERCLOCK: &str = "com.colorful.controlcenter.overclock";

pub struct ControlCenterDbus {
    pub engine: Arc<Mutex<ControlCenterEngine>>,
    pub enforce_polkit: bool,
}

fn to_dbus_err(e: impl std::fmt::Display) -> fdo::Error {
    fdo::Error::Failed(e.to_string())
}

fn parse_power_mode_u8(v: u8) -> fdo::Result<PowerMode> {
    match v {
        0 => Ok(PowerMode::Quiet),
        1 => Ok(PowerMode::PowerSaving),
        2 => Ok(PowerMode::Performance),
        3 => Ok(PowerMode::Entertainment),
        _ => Err(fdo::Error::InvalidArgs(format!(
            "无效的性能模式编号：{v}（合法范围 0..=3）"
        ))),
    }
}

fn parse_fan_mode_u8(v: u8) -> fdo::Result<FanMode> {
    match v {
        0 => Ok(FanMode::Auto),
        1 => Ok(FanMode::Max),
        3 => Ok(FanMode::Silent),
        5 => Ok(FanMode::MaxQ),
        6 => Ok(FanMode::Custom),
        7 => Ok(FanMode::Turbo),
        _ => Err(fdo::Error::InvalidArgs(format!(
            "无效的风扇模式编号：{v}（合法值 0/1/3/5/6/7）"
        ))),
    }
}

/// Pure fail-closed Polkit authorization evaluator (unit-tested independently).
pub(crate) fn evaluate_polkit_decision(
    enforce_polkit: bool,
    uid_result: std::result::Result<u32, String>,
    polkit_result: std::result::Result<bool, String>,
    action_id: &str,
) -> fdo::Result<()> {
    if !enforce_polkit {
        return Ok(());
    }
    let uid = match uid_result {
        Ok(u) => u,
        Err(e) => {
            return Err(fdo::Error::AccessDenied(format!(
                "无法获取调用者 UID（{e}），已拒绝访问（{action_id}）"
            )));
        }
    };
    if uid == 0 {
        return Ok(());
    }
    match polkit_result {
        Ok(true) => Ok(()),
        Ok(false) => Err(fdo::Error::AccessDenied(format!(
            "权限不足：未获得 Polkit 授权（{action_id}）"
        ))),
        Err(e) => Err(fdo::Error::AccessDenied(format!(
            "Polkit 鉴权服务不可用（{e}），严格拒绝访问（{action_id}）"
        ))),
    }
}

impl ControlCenterDbus {
    /// Fail-closed caller authorization for all write methods on System D-Bus.
    async fn authorize_caller(
        &self,
        conn: &Connection,
        hdr: &Header<'_>,
        action_id: &str,
    ) -> fdo::Result<()> {
        if !self.enforce_polkit {
            return Ok(());
        }
        let sender = hdr
            .sender()
            .ok_or_else(|| {
                fdo::Error::AccessDenied(format!("缺少调用者身份标识，已拒绝访问（{action_id}）"))
            })?
            .to_string();

        // 1. Resolve caller UID via org.freedesktop.DBus.GetConnectionUnixUser
        let uid_res: std::result::Result<u32, String> = match conn
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus"),
                "GetConnectionUnixUser",
                &(sender.as_str(),),
            )
            .await
        {
            Ok(reply) => reply
                .body()
                .deserialize::<u32>()
                .map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        };

        if let Ok(0) = uid_res {
            return Ok(());
        }
        if let Err(ref e) = uid_res {
            warn!("D-Bus GetConnectionUnixUser({sender}) failed: {e}");
            return evaluate_polkit_decision(true, uid_res, Ok(false), action_id);
        }

        // 2. Non-root caller: strictly verify via org.freedesktop.PolicyKit1.Authority.CheckAuthorization
        let mut subject_details: HashMap<&str, Value<'_>> = HashMap::new();
        subject_details.insert("name", Value::from(sender.as_str()));
        let subject = ("system-bus-name", subject_details);
        let details: HashMap<&str, &str> = HashMap::new();
        let flags: u32 = 1; // AllowUserInteraction
        let cancellation_id = "";

        let polkit_res: std::result::Result<bool, String> = match conn
            .call_method(
                Some("org.freedesktop.PolicyKit1"),
                "/org/freedesktop/PolicyKit1/Authority",
                Some("org.freedesktop.PolicyKit1.Authority"),
                "CheckAuthorization",
                &(subject, action_id, details, flags, cancellation_id),
            )
            .await
        {
            Ok(reply) => reply
                .body()
                .deserialize::<(bool, bool, HashMap<String, String>)>()
                .map(|(is_authorized, _is_challenge, _details)| is_authorized)
                .map_err(|e| e.to_string()),
            Err(e) => {
                warn!("Polkit CheckAuthorization({sender}, {action_id}) error: {e}");
                Err(e.to_string())
            }
        };

        evaluate_polkit_decision(true, uid_res, polkit_res, action_id)
    }
}

#[interface(name = "com.colorful.ControlCenter1")]
impl ControlCenterDbus {
    /* ==================== Read-Only Query Methods ==================== */

    async fn get_full_state(&self) -> fdo::Result<String> {
        let eng = self.engine.lock().await;
        serde_json::to_string(&eng.full_state()).map_err(to_dbus_err)
    }

    async fn get_telemetry(&self) -> fdo::Result<String> {
        let eng = self.engine.lock().await;
        serde_json::to_string(&eng.telemetry).map_err(to_dbus_err)
    }

    async fn get_capabilities(&self) -> fdo::Result<String> {
        let eng = self.engine.lock().await;
        serde_json::to_string(&eng.capabilities).map_err(to_dbus_err)
    }

    /* ==================== Module 1: Power Mode, GPU MUX, Device Toggles, UI Skin ==================== */

    async fn set_power_mode(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        mode_u8: u8,
    ) -> fdo::Result<String> {
        self.authorize_caller(conn, &hdr, ACTION_MANAGE).await?;
        let mode = parse_power_mode_u8(mode_u8)?;
        let res = {
            let mut eng = self.engine.lock().await;
            eng.set_power_mode(mode).map_err(to_dbus_err)?
        };
        let _ = Self::state_changed(&emitter).await;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    async fn set_gpu_mux_mode(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        mode_u8: u8,
    ) -> fdo::Result<String> {
        self.authorize_caller(conn, &hdr, ACTION_OVERCLOCK).await?;
        let mode = GpuMuxMode::try_from_u8(mode_u8).ok_or_else(|| {
            fdo::Error::InvalidArgs(format!(
                "无效的显卡输出模式编号：{mode_u8}（合法 1-based 值：1=集显, 2=独显直连, 3=混合输出, 4=DDS）"
            ))
        })?;
        let res = {
            let mut eng = self.engine.lock().await;
            eng.set_gpu_mux_mode(mode).map_err(to_dbus_err)?
        };
        let _ = Self::state_changed(&emitter).await;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    async fn clear_gpu_mux_error(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> fdo::Result<String> {
        self.authorize_caller(conn, &hdr, ACTION_MANAGE).await?;
        let res = {
            let mut eng = self.engine.lock().await;
            eng.clear_gpu_mux_error()
        };
        let _ = Self::state_changed(&emitter).await;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    async fn set_device_toggles(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        json: String,
    ) -> fdo::Result<String> {
        self.authorize_caller(conn, &hdr, ACTION_MANAGE).await?;
        let toggles: DeviceToggles = serde_json::from_str(&json).map_err(to_dbus_err)?;
        let (base_res, pending_work) = {
            let mut eng = self.engine.lock().await;
            eng.set_device_toggles_prepared(toggles).map_err(to_dbus_err)?
        };
        // Execute xinput / rfkill / camera USB / flexikey join OUTSIDE the global Mutex (M11)
        let res = if pending_work.is_empty() {
            base_res
        } else {
            pending_work.finish(base_res).await
        };
        let _ = Self::state_changed(&emitter).await;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    async fn set_ui_preferences(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        skin_color_idx: u8,
        language: String,
    ) -> fdo::Result<bool> {
        self.authorize_caller(conn, &hdr, ACTION_MANAGE).await?;
        {
            let mut eng = self.engine.lock().await;
            eng.set_ui_preferences(skin_color_idx, language);
        }
        let _ = Self::state_changed(&emitter).await;
        Ok(true)
    }

    /* ==================== Module 2: Fan Control & Anti-Dust ==================== */

    async fn set_fan_mode(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        mode_u8: u8,
    ) -> fdo::Result<String> {
        self.authorize_caller(conn, &hdr, ACTION_MANAGE).await?;
        let mode = parse_fan_mode_u8(mode_u8)?;
        let res = {
            let mut eng = self.engine.lock().await;
            eng.set_fan_mode(mode).map_err(to_dbus_err)?
        };
        let _ = Self::state_changed(&emitter).await;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    async fn set_fan_offset(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        offset_pct: u8,
    ) -> fdo::Result<String> {
        self.authorize_caller(conn, &hdr, ACTION_MANAGE).await?;
        let res = {
            let mut eng = self.engine.lock().await;
            eng.set_fan_offset(offset_pct).map_err(to_dbus_err)?
        };
        let _ = Self::state_changed(&emitter).await;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    async fn set_fan_curves(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        curves_json: String,
    ) -> fdo::Result<String> {
        self.authorize_caller(conn, &hdr, ACTION_MANAGE).await?;
        let curves: FanCurveSet = serde_json::from_str(&curves_json).map_err(to_dbus_err)?;
        let res = {
            let mut eng = self.engine.lock().await;
            eng.set_fan_curves(curves).map_err(to_dbus_err)?
        };
        let _ = Self::state_changed(&emitter).await;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    async fn run_antidust_now(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> fdo::Result<String> {
        self.authorize_caller(conn, &hdr, ACTION_MANAGE).await?;
        let res = {
            let mut eng = self.engine.lock().await;
            eng.run_antidust_now().map_err(to_dbus_err)?
        };
        let _ = Self::state_changed(&emitter).await;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    async fn set_antidust_schedule(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        cfg_json: String,
    ) -> fdo::Result<String> {
        self.authorize_caller(conn, &hdr, ACTION_MANAGE).await?;
        let cfg: AntiDustConfig = serde_json::from_str(&cfg_json).map_err(to_dbus_err)?;
        let res = {
            let mut eng = self.engine.lock().await;
            eng.set_antidust_schedule(cfg).map_err(to_dbus_err)?
        };
        let _ = Self::state_changed(&emitter).await;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    /* ==================== Module 3: Keyboard LED & Lightbar ==================== */

    async fn set_keyboard_led(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        state_json: String,
    ) -> fdo::Result<String> {
        self.authorize_caller(conn, &hdr, ACTION_MANAGE).await?;
        let state: KeyboardLedState = serde_json::from_str(&state_json).map_err(to_dbus_err)?;
        let res = {
            let mut eng = self.engine.lock().await;
            eng.set_keyboard_led(state).map_err(to_dbus_err)?
        };
        let _ = Self::state_changed(&emitter).await;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    /* ==================== Module 4: Battery Utility & FlexiCharger ==================== */

    async fn set_charge_limits(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        enabled: bool,
        mode: String,
        start_pct: u8,
        stop_pct: u8,
    ) -> fdo::Result<String> {
        self.authorize_caller(conn, &hdr, ACTION_MANAGE).await?;
        let res = {
            let mut eng = self.engine.lock().await;
            eng.set_charge_limits(enabled, mode, start_pct, stop_pct)
                .map_err(to_dbus_err)?
        };
        let _ = Self::state_changed(&emitter).await;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    async fn start_battery_refresh(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> fdo::Result<String> {
        self.authorize_caller(conn, &hdr, ACTION_MANAGE).await?;
        let res = {
            let mut eng = self.engine.lock().await;
            eng.start_battery_refresh().map_err(to_dbus_err)?
        };
        let _ = Self::state_changed(&emitter).await;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    async fn stop_battery_refresh(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> fdo::Result<String> {
        self.authorize_caller(conn, &hdr, ACTION_MANAGE).await?;
        let res = {
            let mut eng = self.engine.lock().await;
            eng.stop_battery_refresh(false).map_err(to_dbus_err)?
        };
        let _ = Self::state_changed(&emitter).await;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    /* ==================== Module 5: Energy Save Utility ==================== */

    async fn set_energy_save_config(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        running: bool,
        locked: bool,
        active_idx: u32,
        profiles_json: String,
        power_plan: String,
    ) -> fdo::Result<String> {
        self.authorize_caller(conn, &hdr, ACTION_MANAGE).await?;
        let profiles: Vec<EnergySaveProfile> =
            serde_json::from_str(&profiles_json).map_err(to_dbus_err)?;
        let res = {
            let mut eng = self.engine.lock().await;
            eng.set_energy_save_config(running, locked, active_idx as usize, profiles, power_plan)
                .map_err(to_dbus_err)?
        };
        let _ = Self::state_changed(&emitter).await;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    async fn set_low_refresh_rate(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        enable: bool,
    ) -> fdo::Result<String> {
        self.authorize_caller(conn, &hdr, ACTION_MANAGE).await?;
        let (avail, is_mock) = {
            let eng = self.engine.lock().await;
            (eng.available_refresh_hz.clone(), eng.acpi.is_none())
        };
        // Execute xrandr / wlr-randr OUTSIDE the global Mutex (M11)
        let (hz, verified, probed_avail) =
            tokio::task::spawn_blocking(move || apply_refresh_rate(enable, &avail, is_mock))
                .await
                .map_err(to_dbus_err)?;
        let res = {
            let mut eng = self.engine.lock().await;
            eng.commit_low_refresh_rate(enable, hz, verified, probed_avail)
        };
        let _ = Self::state_changed(&emitter).await;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    /* ==================== Module 6: Fn Hotkeys & OSD ==================== */

    async fn set_fn_osd_config(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        enabled: bool,
        duration_ms: u32,
        position: String,
    ) -> fdo::Result<bool> {
        self.authorize_caller(conn, &hdr, ACTION_MANAGE).await?;
        {
            let mut eng = self.engine.lock().await;
            eng.set_fn_osd_config(enabled, duration_ms, position);
        }
        let _ = Self::state_changed(&emitter).await;
        Ok(true)
    }

    async fn trigger_test_fn_event(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        raw_code: u32,
    ) -> fdo::Result<String> {
        self.authorize_caller(conn, &hdr, ACTION_MANAGE).await?;
        let (ev, pending_work) = {
            let mut eng = self.engine.lock().await;
            eng.handle_raw_fn_event(raw_code)
        };
        if let Some(work) = pending_work {
            let dummy = WriteVerifyResult {
                ok: true,
                verified: true,
                message: String::new(),
                readback_value: None,
            };
            let _ = work.finish(dummy).await;
        }
        let json = serde_json::to_string(&ev).map_err(to_dbus_err)?;
        let _ = Self::osd_triggered(&emitter, &json).await;
        let _ = Self::state_changed(&emitter).await;
        Ok(json)
    }

    /* ==================== Module 7: Flexikey ==================== */

    async fn set_flexikey_state(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        state_json: String,
    ) -> fdo::Result<String> {
        self.authorize_caller(conn, &hdr, ACTION_OVERCLOCK).await?;
        let state: FlexikeyState = serde_json::from_str(&state_json).map_err(to_dbus_err)?;
        let (res, stop_handle) = {
            let mut eng = self.engine.lock().await;
            eng.set_flexikey_state_detached(state)
        };
        // Join previous worker OUTSIDE the global Mutex (M11)
        if let Some(h) = stop_handle {
            let _ = tokio::task::spawn_blocking(move || h.finish()).await;
        }
        let _ = Self::state_changed(&emitter).await;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    async fn clear_flexikey_heatmap(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> fdo::Result<bool> {
        self.authorize_caller(conn, &hdr, ACTION_MANAGE).await?;
        {
            let mut eng = self.engine.lock().await;
            eng.clear_flexikey_heatmap();
        }
        let _ = Self::state_changed(&emitter).await;
        Ok(true)
    }

    async fn simulate_flexikey_hit(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        key_name: String,
    ) -> fdo::Result<bool> {
        self.authorize_caller(conn, &hdr, ACTION_MANAGE).await?;
        {
            let eng = self.engine.lock().await;
            eng.flexikey.simulate_keypress_for_test(&key_name);
        }
        let _ = Self::state_changed(&emitter).await;
        Ok(true)
    }

    /* ==================== Module 8: CPU Overclocking ==================== */

    async fn apply_cpu_oc(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        req_json: String,
    ) -> fdo::Result<String> {
        self.authorize_caller(conn, &hdr, ACTION_OVERCLOCK).await?;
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
        let res = {
            let mut eng = self.engine.lock().await;
            eng.apply_cpu_oc(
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
            .map_err(to_dbus_err)?
        };
        let _ = Self::state_changed(&emitter).await;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    /* ==================== Module 9: GPU Overclocking ==================== */

    async fn apply_gpu_oc(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        core_offset_mhz: i32,
        vram_offset_mhz: i32,
        risk_acknowledged: bool,
    ) -> fdo::Result<String> {
        self.authorize_caller(conn, &hdr, ACTION_OVERCLOCK).await?;

        let fast_outcome = {
            let mut eng = self.engine.lock().await;
            eng.gpu_oc.state.risk_acknowledged = risk_acknowledged;
            eng.cfg.gpu_risk_acknowledged = risk_acknowledged;
            let (clamped_c, clamped_m) = eng.gpu_oc.clamp_offsets(core_offset_mhz, vram_offset_mhz);
            match eng
                .gpu_oc
                .try_apply_clock_offsets_fast(clamped_c, clamped_m)
                .map_err(to_dbus_err)?
            {
                Some(res) => {
                    eng.cfg.gpu_core_offset_mhz = eng.gpu_oc.state.core_offset_mhz;
                    eng.cfg.gpu_vram_offset_mhz = eng.gpu_oc.state.vram_offset_mhz;
                    eng.persist();
                    Ok(res)
                }
                None => Err((clamped_c, clamped_m)),
            }
        };

        let res = match fast_outcome {
            Ok(res) => res,
            Err((clamped_c, clamped_m)) => {
                // Run blocking nvidia-settings OUTSIDE the global Mutex (M11), only committing on success (M9)
                let ext_res = tokio::task::spawn_blocking(move || {
                    apply_gpu_oc_nvidia_settings(clamped_c, clamped_m)
                })
                .await
                .map_err(to_dbus_err)?
                .map_err(to_dbus_err)?;

                let mut eng = self.engine.lock().await;
                eng.gpu_oc.commit_external_clock_offsets(clamped_c, clamped_m);
                eng.cfg.gpu_core_offset_mhz = clamped_c;
                eng.cfg.gpu_vram_offset_mhz = clamped_m;
                eng.persist();
                ext_res
            }
        };

        let _ = Self::state_changed(&emitter).await;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    async fn fix_gpu_dynamic_boost(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> fdo::Result<String> {
        self.authorize_caller(conn, &hdr, ACTION_OVERCLOCK).await?;
        let is_mock = {
            let eng = self.engine.lock().await;
            eng.gpu_oc.mock_mode
        };
        let res = if is_mock {
            let mut eng = self.engine.lock().await;
            eng.gpu_oc.fix_nvidia_powerd().map_err(to_dbus_err)?
        } else {
            // Run blocking systemctl calls OUTSIDE the global Mutex (M11)
            let (res, dbus_installed, active) =
                tokio::task::spawn_blocking(fix_nvidia_powerd_blocking)
                    .await
                    .map_err(to_dbus_err)?
                    .map_err(to_dbus_err)?;
            let mut eng = self.engine.lock().await;
            eng.gpu_oc.state.nvidia_dbus_installed = dbus_installed;
            eng.gpu_oc.state.nvidia_powerd_active = active;
            eng.gpu_oc.state.dynamic_boost_supported = active;
            res
        };
        let _ = Self::state_changed(&emitter).await;
        serde_json::to_string(&res).map_err(to_dbus_err)
    }

    /* ==================== D-Bus Signals ==================== */

    #[zbus(signal)]
    pub async fn osd_triggered(emitter: &SignalEmitter<'_>, osd_json: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn state_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn launch_app_requested(
        emitter: &SignalEmitter<'_>,
        target_uid: u32,
        command: &str,
    ) -> zbus::Result<()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polkit_evaluator_is_strictly_fail_closed() {
        // Session bus testing skips Polkit
        assert!(evaluate_polkit_decision(false, Err("n/a".into()), Err("n/a".into()), ACTION_MANAGE).is_ok());

        // Root (uid == 0) always allowed
        assert!(evaluate_polkit_decision(true, Ok(0), Ok(false), ACTION_OVERCLOCK).is_ok());

        // Non-root authorized by Polkit -> allowed
        assert!(evaluate_polkit_decision(true, Ok(1000), Ok(true), ACTION_MANAGE).is_ok());

        // Non-root denied by Polkit -> AccessDenied
        let denied = evaluate_polkit_decision(true, Ok(1000), Ok(false), ACTION_OVERCLOCK).unwrap_err();
        assert!(matches!(denied, fdo::Error::AccessDenied(_)));

        // Polkit service failure -> fail-closed AccessDenied (NEVER fallback allow!)
        let err = evaluate_polkit_decision(true, Ok(1000), Err("polkit down".into()), ACTION_MANAGE).unwrap_err();
        assert!(matches!(err, fdo::Error::AccessDenied(_)));

        // UID resolution failure -> fail-closed AccessDenied
        let uid_err = evaluate_polkit_decision(true, Err("unknown sender".into()), Ok(true), ACTION_MANAGE).unwrap_err();
        assert!(matches!(uid_err, fdo::Error::AccessDenied(_)));
    }

    #[test]
    fn dbus_enum_parsers_reject_invalid_values() {
        assert_eq!(parse_power_mode_u8(0).unwrap(), PowerMode::Quiet);
        assert_eq!(parse_power_mode_u8(3).unwrap(), PowerMode::Entertainment);
        assert!(matches!(parse_power_mode_u8(4), Err(fdo::Error::InvalidArgs(_))));

        assert_eq!(parse_fan_mode_u8(0).unwrap(), FanMode::Auto);
        assert_eq!(parse_fan_mode_u8(7).unwrap(), FanMode::Turbo);
        assert!(matches!(parse_fan_mode_u8(2), Err(fdo::Error::InvalidArgs(_))));
        assert!(matches!(parse_fan_mode_u8(99), Err(fdo::Error::InvalidArgs(_))));
    }
}
