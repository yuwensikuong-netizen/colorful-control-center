mod autostart;
mod single_instance;

use cc_protocol::{DBUS_INTERFACE_NAME, DBUS_OBJECT_PATH, DBUS_SERVICE_NAME, FanMode, PowerMode};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::Duration;
use tauri::{
    menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager,
};
use tokio::sync::Mutex;
use tracing::{info, warn};
use zbus::{Connection, MatchRule, MessageStream, Proxy};

const TRAY_ID: &str = "main-tray";

const OSD_CACHE_UNSET: u8 = 0;
const OSD_CACHE_DISABLED: u8 = 1;
const OSD_CACHE_ENABLED: u8 = 2;

static DBUS_CONN: OnceLock<Mutex<Option<Connection>>> = OnceLock::new();
static OSD_ENABLED_CACHE: AtomicU8 = AtomicU8::new(OSD_CACHE_UNSET);
static LAST_TRAY_SNAPSHOT: OnceLock<StdMutex<Option<TrayStateSnapshot>>> = OnceLock::new();

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct TrayStateSnapshot {
    power_mode: Option<PowerMode>,
    fan_mode: Option<FanMode>,
    support_custom_fan: bool,
    support_maxq: bool,
    support_silent_fan: bool,
}

fn parse_tray_snapshot_from_full_state_json(json: &str) -> Option<TrayStateSnapshot> {
    #[derive(serde::Deserialize)]
    struct CapsOnly {
        #[serde(default)]
        support_custom_fan: bool,
        #[serde(default)]
        support_maxq: bool,
        #[serde(default)]
        support_silent_fan: bool,
    }
    #[derive(serde::Deserialize)]
    struct FanOnly {
        mode: FanMode,
    }
    #[derive(serde::Deserialize)]
    struct FullStateTrayOnly {
        capabilities: CapsOnly,
        power_mode: PowerMode,
        fan: FanOnly,
    }
    let parsed = serde_json::from_str::<FullStateTrayOnly>(json).ok()?;
    Some(TrayStateSnapshot {
        power_mode: Some(parsed.power_mode),
        fan_mode: Some(parsed.fan.mode),
        support_custom_fan: parsed.capabilities.support_custom_fan,
        support_maxq: parsed.capabilities.support_maxq,
        support_silent_fan: parsed.capabilities.support_silent_fan,
    })
}

fn tray_power_items(snapshot: &TrayStateSnapshot) -> [(&'static str, &'static str, bool); 4] {
    [
        ("pm_2", "性能模式", snapshot.power_mode == Some(PowerMode::Performance)),
        ("pm_3", "娱乐均衡模式", snapshot.power_mode == Some(PowerMode::Entertainment)),
        ("pm_0", "安静模式", snapshot.power_mode == Some(PowerMode::Quiet)),
        ("pm_1", "省电模式", snapshot.power_mode == Some(PowerMode::PowerSaving)),
    ]
}

fn tray_fan_items(snapshot: &TrayStateSnapshot) -> Vec<(&'static str, &'static str, bool)> {
    let mut items = vec![
        ("fan_0", "自动温控", snapshot.fan_mode == Some(FanMode::Auto)),
        ("fan_1", "最大散热", snapshot.fan_mode == Some(FanMode::Max)),
        ("fan_7", "狂暴强冷", snapshot.fan_mode == Some(FanMode::Turbo)),
    ];
    if snapshot.support_silent_fan {
        items.push(("fan_3", "静音模式", snapshot.fan_mode == Some(FanMode::Silent)));
    }
    if snapshot.support_maxq {
        items.push(("fan_5", "低噪节能 (Max-Q)", snapshot.fan_mode == Some(FanMode::MaxQ)));
    }
    if snapshot.support_custom_fan {
        items.push(("fan_6", "自定义曲线", snapshot.fan_mode == Some(FanMode::Custom)));
    }
    items
}

fn should_notify_osd_for_window(visible: bool, minimized: bool, focused: bool) -> bool {
    !visible || minimized || !focused
}

fn validate_launch_command(raw: &str) -> Result<&str, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("启动命令为空".to_string());
    }
    if trimmed.chars().any(|c| matches!(c, '\0' | '\r' | '\n')) {
        return Err("启动命令包含非法控制字符".to_string());
    }
    Ok(trimmed)
}

fn build_user_launch_command(cmd_str: &str, use_setsid: bool) -> std::process::Command {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let mut cmd = if use_setsid {
        let mut c = Command::new("/usr/bin/setsid");
        c.arg("-f").arg("/bin/sh").arg("-c").arg(cmd_str);
        c
    } else {
        let mut c = Command::new("/bin/sh");
        c.arg("-c").arg(cmd_str);
        c
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    cmd
}

fn current_process_uid() -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self").ok().map(|m| m.uid())
}

fn is_authorized_signal_sender(sender: Option<&str>, expected_owner: Option<&str>) -> bool {
    match (sender, expected_owner) {
        (Some(s), Some(owner)) if !s.is_empty() && !owner.is_empty() => s == owner,
        _ => false,
    }
}

fn should_execute_launch_app(
    sender: Option<&str>,
    expected_owner: Option<&str>,
    target_uid: u32,
    current_uid: Option<u32>,
    session_active: bool,
) -> bool {
    is_authorized_signal_sender(sender, expected_owner)
        && current_uid == Some(target_uid)
        && session_active
}

async fn resolve_daemon_unique_owner(conn: &Connection) -> Option<String> {
    let dbus = zbus::fdo::DBusProxy::new(conn).await.ok()?;
    let bus_name = zbus::names::BusName::try_from(DBUS_SERVICE_NAME).ok()?;
    dbus.get_name_owner(bus_name)
        .await
        .ok()
        .map(|owner| owner.as_str().to_owned())
}

async fn is_current_session_active(current_uid: u32) -> bool {
    if let Ok(sess_id) = std::env::var("XDG_SESSION_ID") {
        let trimmed = sess_id.trim();
        if !trimmed.is_empty() {
            if let Ok(out) = tokio::process::Command::new("loginctl")
                .args(["show-session", trimmed, "-p", "Active", "--value"])
                .output()
                .await
            {
                if out.status.success() {
                    return String::from_utf8_lossy(&out.stdout).trim() == "yes";
                }
            }
        }
    }
    if let Ok(out) = tokio::process::Command::new("loginctl")
        .args(["show-user", &current_uid.to_string(), "-p", "State", "--value"])
        .output()
        .await
    {
        if out.status.success() {
            return String::from_utf8_lossy(&out.stdout).trim() == "active";
        }
    }
    false
}

fn launch_user_command(raw: &str) -> Result<(), String> {
    let cmd_str = validate_launch_command(raw)?;
    let use_setsid = std::path::Path::new("/usr/bin/setsid").is_file();
    let mut child = build_user_launch_command(cmd_str, use_setsid)
        .spawn()
        .map_err(|e| format!("启动用户应用失败 ({cmd_str}): {e}"))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

struct SingleInstanceState(Arc<StdMutex<Option<single_instance::SingleInstanceGuard>>>);

fn set_cached_osd_enabled(enabled: bool) {
    OSD_ENABLED_CACHE.store(
        if enabled {
            OSD_CACHE_ENABLED
        } else {
            OSD_CACHE_DISABLED
        },
        Ordering::Relaxed,
    );
}

fn update_osd_cache_from_full_state_json(json: &str) -> Option<bool> {
    #[derive(serde::Deserialize)]
    struct FnOsdOnly {
        osd_enabled: bool,
    }
    #[derive(serde::Deserialize)]
    struct FullStateOsdOnly {
        fn_osd: Option<FnOsdOnly>,
    }
    let enabled = serde_json::from_str::<FullStateOsdOnly>(json)
        .ok()
        .and_then(|s| s.fn_osd)
        .map(|f| f.osd_enabled)?;
    set_cached_osd_enabled(enabled);
    Some(enabled)
}

async fn is_osd_enabled_cached() -> bool {
    match OSD_ENABLED_CACHE.load(Ordering::Relaxed) {
        OSD_CACHE_ENABLED => true,
        OSD_CACHE_DISABLED => false,
        _ => match call_daemon_no_args("GetFullState").await {
            Ok(json) => update_osd_cache_from_full_state_json(&json).unwrap_or(true),
            Err(_) => true,
        },
    }
}

async fn send_desktop_notification(title: &str, body: &str, sync_tag: Option<&str>, timeout_ms: u32) {
    let timeout = timeout_ms.to_string();
    let mut cmd = tokio::process::Command::new("notify-send");
    cmd.args(["-a", "七彩虹控制中心", "-t", &timeout]);
    if let Some(tag) = sync_tag {
        cmd.args([
            "-h",
            &format!("string:x-canonical-private-synchronous:{tag}"),
        ]);
    }
    cmd.args([title, body]);
    if let Err(e) = cmd.status().await {
        warn!("notify-send unavailable ({e}): {title} - {body}");
    }
}

fn show_main_window_on_main_thread(app: &AppHandle, wait: bool) {
    let app_handle = app.clone();
    if wait {
        let (tx, rx) = std::sync::mpsc::sync_channel::<()>(1);
        if app
            .run_on_main_thread(move || {
                if let Some(w) = app_handle.get_webview_window("main") {
                    let _ = w.unminimize();
                    let _ = w.show();
                    let _ = w.set_focus();
                }
                let _ = tx.send(());
            })
            .is_ok()
        {
            let _ = rx.recv_timeout(Duration::from_secs(1));
        }
    } else {
        let _ = app.run_on_main_thread(move || {
            if let Some(w) = app_handle.get_webview_window("main") {
                let _ = w.unminimize();
                let _ = w.show();
                let _ = w.set_focus();
            }
        });
    }
}

fn cleanup_before_exit(app: &AppHandle) {
    let _ = app.remove_tray_by_id(TRAY_ID);
    if let Some(state) = app.try_state::<SingleInstanceState>() {
        if let Ok(mut guard_opt) = state.0.lock() {
            if let Some(mut guard) = guard_opt.take() {
                guard.shutdown();
            }
        }
    }
}

async fn handle_tray_write_result(app: &AppHandle, action_name: &str, result: Result<String, String>) {
    match result {
        Ok(json) => match serde_json::from_str::<cc_protocol::WriteVerifyResult>(&json) {
            Ok(res) if res.ok => {
                let _ = app.emit("state-changed", ());
                spawn_tray_refresh(app.clone());
            }
            Ok(res) => {
                warn!("Tray {action_name} failed: {}", res.message);
                send_desktop_notification(
                    &format!("{action_name}失败"),
                    &res.message,
                    Some("colorful-tray-error"),
                    3500,
                )
                .await;
            }
            Err(e) => {
                warn!("Tray {action_name} returned invalid JSON ({e}): {json}");
                let _ = app.emit("state-changed", ());
                spawn_tray_refresh(app.clone());
            }
        },
        Err(e) => {
            warn!("Tray {action_name} D-Bus error: {e}");
            send_desktop_notification(
                &format!("{action_name}失败"),
                &e,
                Some("colorful-tray-error"),
                3500,
            )
            .await;
        }
    }
}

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
async fn get_full_state(app: AppHandle) -> Result<String, String> {
    let json = call_daemon_no_args("GetFullState").await?;
    let _ = update_osd_cache_from_full_state_json(&json);
    if let Some(snapshot) = parse_tray_snapshot_from_full_state_json(&json) {
        apply_tray_snapshot(&app, snapshot);
    }
    Ok(json)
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
async fn clear_gpu_mux_error() -> Result<String, String> {
    call_daemon_no_args("ClearGpuMuxError").await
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
    let ok: bool = call_daemon("SetFnOsdConfig", &(enabled, duration_ms, position)).await?;
    if ok {
        set_cached_osd_enabled(enabled);
    }
    Ok(ok)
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
fn get_autostart_enabled() -> Result<bool, String> {
    autostart::is_enabled()
}

#[tauri::command]
fn set_autostart_enabled(enabled: bool) -> Result<bool, String> {
    autostart::set_enabled(enabled)
}

#[tauri::command]
async fn fix_gpu_dynamic_boost() -> Result<String, String> {
    call_daemon_no_args("FixGpuDynamicBoost").await
}

fn spawn_dbus_signal_listener(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let Ok(rule) = MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(DBUS_SERVICE_NAME)
            .and_then(|b| b.interface(DBUS_INTERFACE_NAME))
            .map(|b| b.build())
        else {
            return;
        };

        loop {
            let Ok(conn) = get_dbus_connection().await else {
                tokio::time::sleep(Duration::from_secs(3)).await;
                continue;
            };
            let mut expected_owner = resolve_daemon_unique_owner(&conn).await;
            let Ok(mut stream) = MessageStream::for_match_rule(rule.clone(), &conn, Some(32)).await else {
                invalidate_dbus_connection(&conn).await;
                tokio::time::sleep(Duration::from_secs(3)).await;
                continue;
            };
            info!("Listening for D-Bus signals on {DBUS_INTERFACE_NAME} from {DBUS_SERVICE_NAME}");
            loop {
                let next_msg = std::future::poll_fn(|cx| {
                    use std::pin::Pin;
                    use zbus::export::futures_core::Stream;
                    Pin::new(&mut stream).poll_next(cx)
                })
                .await;

                match next_msg {
                    Some(Ok(msg)) => {
                        let sender_str = msg.header().sender().map(|s| s.as_str().to_owned());
                        if !is_authorized_signal_sender(sender_str.as_deref(), expected_owner.as_deref()) {
                            expected_owner = resolve_daemon_unique_owner(&conn).await;
                            if !is_authorized_signal_sender(sender_str.as_deref(), expected_owner.as_deref()) {
                                warn!(
                                    "Ignoring spoofed/unauthorized D-Bus signal from {:?} (expected {:?})",
                                    sender_str, expected_owner
                                );
                                continue;
                            }
                        }

                        let member = msg.header().member().map(|m| m.as_str().to_owned());
                        match member.as_deref() {
                            Some("OsdTriggered") => {
                                if let Ok(json) = msg.body().deserialize::<String>() {
                                    let _ = app.emit("osd-event", json.clone());
                                    if let Ok(ev) = serde_json::from_str::<cc_protocol::OsdEvent>(&json) {
                                        if ev.event_id == 149 || ev.event_id == 89 {
                                            show_main_window_on_main_thread(&app, false);
                                        } else {
                                            let should_notify = match app.get_webview_window("main") {
                                                Some(win) => should_notify_osd_for_window(
                                                    win.is_visible().unwrap_or(true),
                                                    win.is_minimized().unwrap_or(false),
                                                    win.is_focused().unwrap_or(false),
                                                ),
                                                None => true,
                                            };
                                            if should_notify && is_osd_enabled_cached().await {
                                                send_desktop_notification(
                                                    &ev.title,
                                                    &ev.subtitle,
                                                    Some("colorful-osd"),
                                                    1800,
                                                )
                                                .await;
                                            }
                                        }
                                    }
                                }
                            }
                            Some("StateChanged") => {
                                let _ = app.emit("state-changed", ());
                                spawn_tray_refresh(app.clone());
                            }
                            Some("LaunchAppRequested") => {
                                if let Ok((target_uid, command)) = msg.body().deserialize::<(u32, String)>() {
                                    let current_uid = current_process_uid();
                                    if current_uid != Some(target_uid) {
                                        warn!(
                                            "Ignoring LaunchAppRequested for uid {target_uid} (current uid: {current_uid:?})"
                                        );
                                        continue;
                                    }
                                    let active = is_current_session_active(target_uid).await;
                                    if !should_execute_launch_app(
                                        sender_str.as_deref(),
                                        expected_owner.as_deref(),
                                        target_uid,
                                        current_uid,
                                        active,
                                    ) {
                                        warn!(
                                            "Ignoring LaunchAppRequested for uid {target_uid} (session inactive)"
                                        );
                                        continue;
                                    }
                                    if let Err(e) = launch_user_command(&command) {
                                        warn!("LaunchAppRequested ignored ({command:?}): {e}");
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    Some(Err(e)) => warn!("D-Bus signal stream error: {e}"),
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

fn build_tray_menu(app: &AppHandle, snapshot: &TrayStateSnapshot) -> tauri::Result<Menu<tauri::Wry>> {
    let show_item = MenuItem::with_id(app, "toggle", "显示 / 隐藏控制中心", true, None::<&str>)?;
    let sep1 = PredefinedMenuItem::separator(app)?;

    let power_specs = tray_power_items(snapshot);
    let mut power_checks = Vec::with_capacity(power_specs.len());
    for (id, label, checked) in power_specs {
        power_checks.push(CheckMenuItem::with_id(app, id, label, true, checked, None::<&str>)?);
    }
    let power_refs: Vec<&dyn tauri::menu::IsMenuItem<tauri::Wry>> =
        power_checks.iter().map(|i| i as &dyn tauri::menu::IsMenuItem<tauri::Wry>).collect();
    let power_menu = Submenu::with_items(app, "性能模式", true, &power_refs)?;

    let fan_specs = tray_fan_items(snapshot);
    let mut fan_checks = Vec::with_capacity(fan_specs.len());
    for (id, label, checked) in fan_specs {
        fan_checks.push(CheckMenuItem::with_id(app, id, label, true, checked, None::<&str>)?);
    }
    let fan_refs: Vec<&dyn tauri::menu::IsMenuItem<tauri::Wry>> =
        fan_checks.iter().map(|i| i as &dyn tauri::menu::IsMenuItem<tauri::Wry>).collect();
    let fan_menu = Submenu::with_items(app, "风扇策略", true, &fan_refs)?;

    let sep2 = PredefinedMenuItem::separator(app)?;
    let quit_item = MenuItem::with_id(app, "quit", "退出控制中心", true, None::<&str>)?;

    Menu::with_items(app, &[&show_item, &sep1, &power_menu, &fan_menu, &sep2, &quit_item])
}

fn apply_tray_snapshot(app: &AppHandle, snapshot: TrayStateSnapshot) {
    let cache = LAST_TRAY_SNAPSHOT.get_or_init(|| StdMutex::new(None));
    if let Ok(mut guard) = cache.lock() {
        if guard.as_ref() == Some(&snapshot) {
            return;
        }
        *guard = Some(snapshot.clone());
    }
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        match build_tray_menu(app, &snapshot) {
            Ok(menu) => {
                if let Err(e) = tray.set_menu(Some(menu)) {
                    warn!("Failed to update tray menu: {e}");
                }
            }
            Err(e) => warn!("Failed to build updated tray menu: {e}"),
        }
    }
}

fn spawn_tray_refresh(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        if let Ok(json) = call_daemon_no_args("GetFullState").await {
            let _ = update_osd_cache_from_full_state_json(&json);
            if let Some(snapshot) = parse_tray_snapshot_from_full_state_json(&json) {
                apply_tray_snapshot(&app, snapshot);
            }
        }
    });
}

fn setup_tray(app: &tauri::App) -> tauri::Result<()> {
    let initial = TrayStateSnapshot::default();
    let menu = build_tray_menu(app.handle(), &initial)?;
    let cache = LAST_TRAY_SNAPSHOT.get_or_init(|| StdMutex::new(None));
    if let Ok(mut guard) = cache.lock() {
        *guard = Some(initial);
    }

    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .menu(&menu)
        .tooltip("七彩虹控制中心")
        .on_menu_event(|app, event| match event.id.as_ref() {
            "toggle" => toggle_main_window(app),
            "quit" => {
                cleanup_before_exit(app);
                app.exit(0);
            }
            id if id.starts_with("pm_") => {
                if let Ok(m) = id[3..].parse::<u8>() {
                    let app_handle = app.clone();
                    tauri::async_runtime::spawn(async move {
                        let res = set_power_mode(m).await;
                        handle_tray_write_result(&app_handle, "性能模式切换", res).await;
                    });
                }
            }
            id if id.starts_with("fan_") => {
                if let Ok(m) = id[4..].parse::<u8>() {
                    let app_handle = app.clone();
                    tauri::async_runtime::spawn(async move {
                        let res = set_fan_mode(m).await;
                        handle_tray_write_result(&app_handle, "风扇策略切换", res).await;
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

    // `--minimized` (used by login autostart): start silently in the tray, never raise a window.
    let start_minimized = std::env::args()
        .skip(1)
        .any(|a| a == "--minimized" || a == "--tray");

    // Enforce single instance BEFORE creating any Tauri tray icon or window.
    // A silent (--minimized) duplicate must not steal focus from the running instance.
    let instance_guard = match single_instance::acquire_default(!start_minimized) {
        Ok(single_instance::AcquireOutcome::AlreadyRunning) => {
            if start_minimized {
                info!("Another instance of Colorful Control Center is already running; silent --minimized start exits.");
            } else {
                info!("Another instance of Colorful Control Center is already running; existing window activated.");
            }
            std::process::exit(0);
        }
        Ok(single_instance::AcquireOutcome::Primary(guard)) => {
            info!(
                "Single-instance socket bound at {}",
                guard.socket_path().display()
            );
            Some(guard)
        }
        Err(e) => {
            warn!("Single-instance lock unavailable ({e}); continuing startup");
            None
        }
    };
    let single_instance_state = Arc::new(StdMutex::new(instance_guard));
    let setup_instance_state = Arc::clone(&single_instance_state);

    let app = tauri::Builder::default()
        .manage(SingleInstanceState(single_instance_state))
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .setup(move |app| {
            if let Ok(mut guard_opt) = setup_instance_state.lock() {
                if let Some(guard) = guard_opt.as_mut() {
                    let app_handle = app.handle().clone();
                    guard.start_listener(move || {
                        show_main_window_on_main_thread(&app_handle, true);
                    });
                }
            }
            let tray_ok = match setup_tray(app) {
                Ok(()) => true,
                Err(e) => {
                    warn!("Tray icon setup skipped: {e}");
                    false
                }
            };
            // The window starts hidden (tauri.conf.json). Show it for a normal launch, and also when the
            // tray failed so a --minimized start can never leave the app invisible and unreachable.
            if !start_minimized || !tray_ok {
                show_main_window_on_main_thread(app.handle(), false);
            }
            if tray_ok {
                spawn_tray_refresh(app.handle().clone());
            }
            spawn_dbus_signal_listener(app.handle().clone());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_full_state,
            get_telemetry,
            set_power_mode,
            set_gpu_mux_mode,
            clear_gpu_mux_error,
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
            get_autostart_enabled,
            set_autostart_enabled,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Colorful Control Center");

    app.run(|app_handle, event| {
        if let tauri::RunEvent::Exit = event {
            cleanup_before_exit(app_handle);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osd_cache_updates_from_full_state_json() {
        assert_eq!(
            update_osd_cache_from_full_state_json(r#"{"fn_osd":{"osd_enabled":false}}"#),
            Some(false)
        );
        assert_eq!(OSD_ENABLED_CACHE.load(Ordering::Relaxed), OSD_CACHE_DISABLED);

        assert_eq!(
            update_osd_cache_from_full_state_json(r#"{"fn_osd":{"osd_enabled":true}}"#),
            Some(true)
        );
        assert_eq!(OSD_ENABLED_CACHE.load(Ordering::Relaxed), OSD_CACHE_ENABLED);

        assert_eq!(update_osd_cache_from_full_state_json(r#"{"other":1}"#), None);
    }

    #[test]
    fn tray_snapshot_parses_capabilities_and_modes() {
        let json = r#"{
            "capabilities": {
                "support_custom_fan": true,
                "support_maxq": false,
                "support_silent_fan": false
            },
            "power_mode": "performance",
            "fan": { "mode": "custom" }
        }"#;
        let snap = parse_tray_snapshot_from_full_state_json(json).expect("valid snapshot");
        assert_eq!(snap.power_mode, Some(PowerMode::Performance));
        assert_eq!(snap.fan_mode, Some(FanMode::Custom));
        assert!(snap.support_custom_fan);
        assert!(!snap.support_maxq);
        assert!(!snap.support_silent_fan);

        let p_items = tray_power_items(&snap);
        assert_eq!(p_items[0], ("pm_2", "性能模式", true));
        assert_eq!(p_items[1].2, false);

        let f_items = tray_fan_items(&snap);
        let ids: Vec<&str> = f_items.iter().map(|i| i.0).collect();
        assert_eq!(ids, vec!["fan_0", "fan_1", "fan_7", "fan_6"]);
        assert!(f_items.iter().find(|i| i.0 == "fan_6").unwrap().2);
        assert!(!f_items.iter().find(|i| i.0 == "fan_0").unwrap().2);
    }

    #[test]
    fn tray_fan_items_respect_silent_and_maxq_capabilities() {
        let snap = TrayStateSnapshot {
            power_mode: Some(PowerMode::Quiet),
            fan_mode: Some(FanMode::Silent),
            support_custom_fan: false,
            support_maxq: true,
            support_silent_fan: true,
        };
        let ids: Vec<&str> = tray_fan_items(&snap).iter().map(|i| i.0).collect();
        assert_eq!(ids, vec!["fan_0", "fan_1", "fan_7", "fan_3", "fan_5"]);
        assert!(tray_fan_items(&snap).iter().find(|i| i.0 == "fan_3").unwrap().2);
    }

    #[test]
    fn osd_notification_triggers_when_hidden_minimized_or_unfocused() {
        assert!(!should_notify_osd_for_window(true, false, true));
        assert!(should_notify_osd_for_window(true, false, false));
        assert!(should_notify_osd_for_window(true, true, true));
        assert!(should_notify_osd_for_window(false, false, true));
    }

    #[test]
    fn launch_command_validation_trims_and_rejects_empty_or_newlines() {
        assert!(validate_launch_command("").is_err());
        assert!(validate_launch_command("   \t  ").is_err());
        assert!(validate_launch_command("firefox\nid").is_err());
        assert!(validate_launch_command("firefox\0").is_err());
        assert_eq!(validate_launch_command("  firefox --new-window  "), Ok("firefox --new-window"));

        let cmd = build_user_launch_command("firefox --new-window", true);
        assert_eq!(cmd.get_program(), "/usr/bin/setsid");
        let args: Vec<_> = cmd.get_args().collect();
        assert_eq!(args, ["-f", "/bin/sh", "-c", "firefox --new-window"]);
    }

    #[test]
    fn dbus_signal_sender_and_launch_uid_checks_reject_spoofing() {
        assert!(!is_authorized_signal_sender(Some(":1.99"), Some(":1.42")));
        assert!(!is_authorized_signal_sender(None, Some(":1.42")));
        assert!(!is_authorized_signal_sender(Some(":1.42"), None));
        assert!(!is_authorized_signal_sender(Some(""), Some("")));
        assert!(is_authorized_signal_sender(Some(":1.42"), Some(":1.42")));

        assert!(!should_execute_launch_app(
            Some(":1.99"),
            Some(":1.42"),
            1000,
            Some(1000),
            true
        ));
        assert!(!should_execute_launch_app(
            Some(":1.42"),
            Some(":1.42"),
            1001,
            Some(1000),
            true
        ));
        assert!(!should_execute_launch_app(
            Some(":1.42"),
            Some(":1.42"),
            1000,
            None,
            true
        ));
        assert!(!should_execute_launch_app(
            Some(":1.42"),
            Some(":1.42"),
            1000,
            Some(1000),
            false
        ));
        assert!(should_execute_launch_app(
            Some(":1.42"),
            Some(":1.42"),
            1000,
            Some(1000),
            true
        ));
        assert!(current_process_uid().is_some());
    }
}
