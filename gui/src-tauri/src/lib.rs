use cc_protocol::{DBUS_INTERFACE_NAME, DBUS_OBJECT_PATH, DBUS_SERVICE_NAME};
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;
use tauri::{
    menu::{Menu, MenuItem, PredefinedMenuItem, Submenu},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager,
};
use tokio::sync::Mutex;
use tracing::{info, warn};
use zbus::{Connection, MatchRule, MessageStream, Proxy};

static DBUS_CONN: OnceLock<Mutex<Option<Connection>>> = OnceLock::new();

fn dbus_cache() -> &'static Mutex<Option<Connection>> {
    DBUS_CONN.get_or_init(|| Mutex::new(None))
}

async fn connect_fresh_dbus() -> Result<Connection, String> {
    // Prefer System D-Bus when colorful-ccd owns the service name there; fallback to Session D-Bus (dev/mock).
    if let Ok(sys) = Connection::system().await {
        if let Ok(dbus) = zbus::fdo::DBusProxy::new(&sys).await {
            if let Ok(bus_name) = zbus::names::BusName::try_from(DBUS_SERVICE_NAME) {
                if dbus.name_has_owner(bus_name).await.unwrap_or(false) {
                    return Ok(sys);
                }
            }
        }
    }
    Connection::session()
        .await
        .map_err(|e| format!("无法连接 colorful-ccd 后台服务（请检查 systemctl status colorful-ccd）: {e}"))
}

async fn get_dbus_connection() -> Result<Connection, String> {
    let mut guard = dbus_cache().lock().await;
    if let Some(conn) = guard.as_ref() {
        return Ok(conn.clone());
    }
    let conn = connect_fresh_dbus().await?;
    *guard = Some(conn.clone());
    Ok(conn)
}

async fn invalidate_dbus_connection(failed: &Connection) {
    let mut guard = dbus_cache().lock().await;
    let should_clear = match guard.as_ref() {
        Some(cached) => cached.unique_name() == failed.unique_name(),
        None => false,
    };
    if should_clear {
        *guard = None;
    }
}

fn is_daemon_application_error(err: &zbus::Error) -> Option<String> {
    if let zbus::Error::MethodError(name, desc, _) = err {
        if name.as_str() == "org.freedesktop.DBus.Error.Failed" {
            return Some(desc.clone().unwrap_or_else(|| err.to_string()));
        }
    }
    None
}

async fn call_daemon_once<B, R>(conn: &Connection, method: &str, body: &B) -> Result<R, zbus::Error>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
    R: for<'d> serde::Deserialize<'d> + zbus::zvariant::Type,
{
    let proxy = Proxy::new(conn, DBUS_SERVICE_NAME, DBUS_OBJECT_PATH, DBUS_INTERFACE_NAME).await?;
    proxy.call(method, body).await
}

async fn call_daemon<B, R>(method: &str, body: &B) -> Result<R, String>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
    R: for<'d> serde::Deserialize<'d> + zbus::zvariant::Type,
{
    let conn = get_dbus_connection().await?;
    match call_daemon_once(&conn, method, body).await {
        Ok(resp) => Ok(resp),
        Err(first_err) => {
            if let Some(msg) = is_daemon_application_error(&first_err) {
                return Err(msg);
            }
            warn!("D-Bus call {method} failed ({first_err}); dropping cached connection and reconnecting");
            invalidate_dbus_connection(&conn).await;

            let fresh_conn = get_dbus_connection().await?;
            match call_daemon_once(&fresh_conn, method, body).await {
                Ok(resp) => Ok(resp),
                Err(second_err) => {
                    if let Some(msg) = is_daemon_application_error(&second_err) {
                        return Err(msg);
                    }
                    invalidate_dbus_connection(&fresh_conn).await;
                    Err(format!(
                        "无法调用后台服务 {method}（请检查 colorful-ccd 服务状态）: {second_err}"
                    ))
                }
            }
        }
    }
}

async fn call_daemon_no_args(method: &str) -> Result<String, String> {
    call_daemon(method, &()).await
}

async fn call_daemon_u8(method: &str, arg: u8) -> Result<String, String> {
    call_daemon(method, &(arg,)).await
}

async fn call_daemon_str(method: &str, arg: String) -> Result<String, String> {
    call_daemon(method, &(arg,)).await
}

#[tauri::command]
async fn get_full_state() -> Result<String, String> {
    call_daemon_no_args("GetFullState").await
}

#[tauri::command]
async fn get_telemetry() -> Result<String, String> {
    call_daemon_no_args("GetTelemetry").await
}

#[tauri::command]
async fn set_power_mode(mode: u8) -> Result<String, String> {
    call_daemon_u8("SetPowerMode", mode).await
}

#[tauri::command]
async fn set_gpu_mux_mode(mode: u8) -> Result<String, String> {
    call_daemon_u8("SetGpuMuxMode", mode).await
}

#[tauri::command]
async fn set_device_toggles(json: String) -> Result<String, String> {
    call_daemon_str("SetDeviceToggles", json).await
}

#[tauri::command]
async fn set_ui_preferences(skin_color_idx: u8, language: String) -> Result<bool, String> {
    call_daemon("SetUiPreferences", &(skin_color_idx, language)).await
}

#[tauri::command]
async fn set_fan_mode(mode: u8) -> Result<String, String> {
    call_daemon_u8("SetFanMode", mode).await
}

#[tauri::command]
async fn set_fan_offset(offset_pct: u8) -> Result<String, String> {
    call_daemon_u8("SetFanOffset", offset_pct).await
}

#[tauri::command]
async fn set_fan_curves(curves_json: String) -> Result<String, String> {
    call_daemon_str("SetFanCurves", curves_json).await
}

#[tauri::command]
async fn run_antidust_now() -> Result<String, String> {
    call_daemon_no_args("RunAntidustNow").await
}

#[tauri::command]
async fn set_antidust_schedule(cfg_json: String) -> Result<String, String> {
    call_daemon_str("SetAntidustSchedule", cfg_json).await
}

#[tauri::command]
async fn set_keyboard_led(state_json: String) -> Result<String, String> {
    call_daemon_str("SetKeyboardLed", state_json).await
}

#[tauri::command]
async fn set_charge_limits(enabled: bool, mode: String, start_pct: u8, stop_pct: u8) -> Result<String, String> {
    call_daemon("SetChargeLimits", &(enabled, mode, start_pct, stop_pct)).await
}

#[tauri::command]
async fn start_battery_refresh() -> Result<String, String> {
    call_daemon_no_args("StartBatteryRefresh").await
}

#[tauri::command]
async fn stop_battery_refresh() -> Result<String, String> {
    call_daemon_no_args("StopBatteryRefresh").await
}

#[tauri::command]
async fn set_energy_save_config(
    running: bool,
    locked: bool,
    active_idx: u32,
    profiles_json: String,
    power_plan: String,
) -> Result<String, String> {
    call_daemon(
        "SetEnergySaveConfig",
        &(running, locked, active_idx, profiles_json, power_plan),
    )
    .await
}

#[tauri::command]
async fn set_low_refresh_rate(enable: bool) -> Result<String, String> {
    call_daemon("SetLowRefreshRate", &(enable,)).await
}

#[tauri::command]
async fn set_fn_osd_config(enabled: bool, duration_ms: u32, position: String) -> Result<bool, String> {
    call_daemon("SetFnOsdConfig", &(enabled, duration_ms, position)).await
}

#[tauri::command]
async fn trigger_test_fn_event(raw_code: u32) -> Result<String, String> {
    call_daemon("TriggerTestFnEvent", &(raw_code,)).await
}

#[tauri::command]
async fn set_flexikey_state(state_json: String) -> Result<String, String> {
    call_daemon_str("SetFlexikeyState", state_json).await
}

#[tauri::command]
async fn clear_flexikey_heatmap() -> Result<bool, String> {
    call_daemon("ClearFlexikeyHeatmap", &()).await
}

#[tauri::command]
async fn simulate_flexikey_hit(key_name: String) -> Result<bool, String> {
    call_daemon("SimulateFlexikeyHit", &(key_name,)).await
}

#[tauri::command]
async fn apply_cpu_oc(req_json: String) -> Result<String, String> {
    call_daemon_str("ApplyCpuOc", req_json).await
}

#[tauri::command]
async fn apply_gpu_oc(
    core_offset_mhz: i32,
    vram_offset_mhz: i32,
    risk_acknowledged: bool,
) -> Result<String, String> {
    call_daemon(
        "ApplyGpuOc",
        &(core_offset_mhz, vram_offset_mhz, risk_acknowledged),
    )
    .await
}

#[tauri::command]
async fn fix_gpu_dynamic_boost() -> Result<String, String> {
    call_daemon_no_args("FixGpuDynamicBoost").await
}

fn spawn_osd_signal_listener(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let Ok(rule) = MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface(DBUS_INTERFACE_NAME)
            .and_then(|b| b.member("OsdTriggered"))
            .map(|b| b.build())
        else {
            return;
        };

        loop {
            let Ok(conn) = get_dbus_connection().await else {
                tokio::time::sleep(Duration::from_secs(3)).await;
                continue;
            };
            let Ok(mut stream) = MessageStream::for_match_rule(rule.clone(), &conn, Some(16)).await else {
                invalidate_dbus_connection(&conn).await;
                tokio::time::sleep(Duration::from_secs(3)).await;
                continue;
            };
            info!("Listening for D-Bus OsdTriggered signals from colorful-ccd");
            loop {
                let next_msg = std::future::poll_fn(|cx| {
                    use std::pin::Pin;
                    use zbus::export::futures_core::Stream;
                    Pin::new(&mut stream).poll_next(cx)
                })
                .await;

                match next_msg {
                    Some(Ok(msg)) => {
                        if let Ok(json) = msg.body().deserialize::<String>() {
                            let _ = app.emit("osd-event", json.clone());
                            // Also show lightweight system notification when window is hidden/minimized
                            if let Some(win) = app.get_webview_window("main") {
                                if let Ok(ev) = serde_json::from_str::<cc_protocol::OsdEvent>(&json) {
                                    if ev.event_id == 149 || ev.event_id == 89 {
                                        let _ = win.unminimize();
                                        let _ = win.show();
                                        let _ = win.set_focus();
                                    } else if !win.is_visible().unwrap_or(true) {
                                        let osd_enabled = get_full_state()
                                            .await
                                            .ok()
                                            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
                                            .and_then(|v| v.get("fn_osd")?.get("osd_enabled")?.as_bool())
                                            .unwrap_or(true);
                                        if osd_enabled {
                                            let _ = Command::new("notify-send")
                                                .args([
                                                    "-a",
                                                    "Colorful Control Center",
                                                    "-t",
                                                    "1800",
                                                    "-h",
                                                    "string:x-canonical-private-synchronous:colorful-osd",
                                                    &ev.title,
                                                    &ev.subtitle,
                                                ])
                                                .spawn();
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Some(Err(e)) => warn!("OSD D-Bus stream error: {e}"),
                    None => {
                        invalidate_dbus_connection(&conn).await;
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        break;
                    }
                }
            }
        }
    });
}

fn toggle_main_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let visible = w.is_visible().unwrap_or(false);
        let minimized = w.is_minimized().unwrap_or(false);
        if visible && !minimized {
            let _ = w.hide();
        } else {
            let _ = w.unminimize();
            let _ = w.show();
            let _ = w.set_focus();
        }
    }
}

fn setup_tray(app: &tauri::App) -> tauri::Result<()> {
    let show_item = MenuItem::with_id(app, "toggle", "显示 / 隐藏控制中心", true, None::<&str>)?;
    let sep1 = PredefinedMenuItem::separator(app)?;

    let pm_perf = MenuItem::with_id(app, "pm_2", "性能模式", true, None::<&str>)?;
    let pm_ent = MenuItem::with_id(app, "pm_3", "娱乐均衡模式", true, None::<&str>)?;
    let pm_quiet = MenuItem::with_id(app, "pm_0", "安静模式", true, None::<&str>)?;
    let pm_save = MenuItem::with_id(app, "pm_1", "省电模式", true, None::<&str>)?;
    let power_menu = Submenu::with_items(app, "性能模式", true, &[&pm_perf, &pm_ent, &pm_quiet, &pm_save])?;

    let fan_auto = MenuItem::with_id(app, "fan_0", "自动温控", true, None::<&str>)?;
    let fan_max = MenuItem::with_id(app, "fan_1", "最大散热", true, None::<&str>)?;
    let fan_custom = MenuItem::with_id(app, "fan_6", "自定义曲线", true, None::<&str>)?;
    let fan_menu = Submenu::with_items(app, "风扇策略", true, &[&fan_auto, &fan_max, &fan_custom])?;

    let sep2 = PredefinedMenuItem::separator(app)?;
    let quit_item = MenuItem::with_id(app, "quit", "退出控制中心", true, None::<&str>)?;

    let menu = Menu::with_items(app, &[&show_item, &sep1, &power_menu, &fan_menu, &sep2, &quit_item])?;

    let mut builder = TrayIconBuilder::new()
        .menu(&menu)
        .tooltip("七彩虹控制中心")
        .on_menu_event(|app, event| match event.id.as_ref() {
            "toggle" => toggle_main_window(app),
            "quit" => app.exit(0),
            id if id.starts_with("pm_") => {
                if let Ok(m) = id[3..].parse::<u8>() {
                    tauri::async_runtime::spawn(async move {
                        let _ = set_power_mode(m).await;
                    });
                }
            }
            id if id.starts_with("fan_") => {
                if let Ok(m) = id[4..].parse::<u8>() {
                    tauri::async_runtime::spawn(async move {
                        let _ = set_fan_mode(m).await;
                    });
                }
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                toggle_main_window(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    let _tray = builder.build(app)?;
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    tauri::Builder::default()
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .setup(|app| {
            if let Err(e) = setup_tray(app) {
                warn!("Tray icon setup skipped: {e}");
            }
            spawn_osd_signal_listener(app.handle().clone());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_full_state,
            get_telemetry,
            set_power_mode,
            set_gpu_mux_mode,
            set_device_toggles,
            set_ui_preferences,
            set_fan_mode,
            set_fan_offset,
            set_fan_curves,
            run_antidust_now,
            set_antidust_schedule,
            set_keyboard_led,
            set_charge_limits,
            start_battery_refresh,
            stop_battery_refresh,
            set_energy_save_config,
            set_low_refresh_rate,
            set_fn_osd_config,
            trigger_test_fn_event,
            set_flexikey_state,
            clear_flexikey_heatmap,
            simulate_flexikey_hit,
            apply_cpu_oc,
            apply_gpu_oc,
            fix_gpu_dynamic_boost,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Colorful Control Center");
}
