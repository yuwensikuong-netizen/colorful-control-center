mod backend;
mod config;
mod dbus_service;

use crate::backend::acpi_ioctl::AcpiIoctlBackend;
use crate::backend::energy_save::{
    apply_refresh_rate, detect_active_graphical_session, probe_refresh_rates_opt,
    set_touchpad_enabled, GraphicalSession,
};
use crate::backend::ControlCenterEngine;
use crate::config::default_config_path;
use crate::dbus_service::ControlCenterDbus;
use anyhow::Result;
use cc_protocol::{WriteVerifyResult, DBUS_OBJECT_PATH, DBUS_SERVICE_NAME};
use clap::Parser;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::{mpsc, Mutex};
use tracing::{error, info, warn};
use zbus::connection::Builder;

#[derive(Parser, Debug)]
#[command(name = "colorful-ccd", about = "Colorful / Clevo Control Center Linux Daemon")]
struct Args {
    /// Run with simulated Colorful X15 AT 2022 hardware instead of /dev/colorful_clevo
    #[arg(long)]
    mock: bool,

    /// Connect to the Session D-Bus instead of System D-Bus (for unprivileged testing)
    #[arg(long)]
    session: bool,

    /// Bypass model write safety guard on unverified Clevo chassis
    #[arg(long)]
    force_write: bool,

    /// Override configuration file path
    #[arg(long)]
    config: Option<PathBuf>,
}

/// Resolve a safe non-root target UID from an active local graphical session (BL-1).
/// Never falls back to UID 0 or unauthenticated broadcast when no active local session exists.
fn resolve_target_uid_from_session(session: Option<&GraphicalSession>) -> Option<u32> {
    let sess = session?;
    if sess.uid == 0 {
        return None;
    }
    Some(sess.uid)
}

fn resolve_launch_target_uid(session_mode: bool) -> Option<u32> {
    if session_mode {
        let uid = unsafe { libc::geteuid() };
        return (uid > 0).then_some(uid);
    }
    let sess = detect_active_graphical_session();
    resolve_target_uid_from_session(sess.as_ref())
}

async fn emit_state_changed(conn: &zbus::Connection) {
    if let Ok(iface_ref) = conn
        .object_server()
        .interface::<_, ControlCenterDbus>(DBUS_OBJECT_PATH)
        .await
    {
        let _ = ControlCenterDbus::state_changed(iface_ref.signal_emitter()).await;
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();
    let env_force = std::env::var("COLORFUL_FORCE_WRITE")
        .map(|v| v == "1")
        .unwrap_or(false);
    let cfg_path = args.config.unwrap_or_else(default_config_path);

    let (launch_tx, mut launch_rx) = mpsc::unbounded_channel::<String>();
    let engine = Arc::new(Mutex::new(ControlCenterEngine::init_with_launch_channel(
        cfg_path,
        args.mock,
        args.force_write || env_force,
        Some(launch_tx),
    )));

    let svc = ControlCenterDbus {
        engine: engine.clone(),
        enforce_polkit: !args.session,
    };

    let conn = if args.session {
        info!("Binding to Session D-Bus as {DBUS_SERVICE_NAME} (Polkit disabled for --session)");
        Builder::session()?
            .name(DBUS_SERVICE_NAME)?
            .serve_at(DBUS_OBJECT_PATH, svc)?
            .build()
            .await?
    } else {
        info!("Binding to System D-Bus as {DBUS_SERVICE_NAME} (Polkit fail-closed enabled)");
        Builder::system()?
            .name(DBUS_SERVICE_NAME)?
            .serve_at(DBUS_OBJECT_PATH, svc)?
            .build()
            .await?
    };

    // Task 0: Broadcast Flexikey `LaunchAppRequested(target_uid, command)` ONLY to the active
    // local graphical session UID (BL-1: never broadcast unauthenticated or to UID 0).
    {
        let conn_clone = conn.clone();
        let session_mode = args.session;
        tokio::spawn(async move {
            while let Some(command) = launch_rx.recv().await {
                let target_uid = tokio::task::spawn_blocking(move || {
                    resolve_launch_target_uid(session_mode)
                })
                .await
                .ok()
                .flatten();

                let Some(uid) = target_uid else {
                    warn!(
                        "Dropped LaunchAppRequested('{}'): no active non-root local graphical session",
                        command
                    );
                    continue;
                };

                if let Ok(iface_ref) = conn_clone
                    .object_server()
                    .interface::<_, ControlCenterDbus>(DBUS_OBJECT_PATH)
                    .await
                {
                    if let Err(e) = ControlCenterDbus::launch_app_requested(
                        iface_ref.signal_emitter(),
                        uid,
                        &command,
                    )
                    .await
                    {
                        warn!("Failed to emit LaunchAppRequested signal: {e}");
                    }
                }
            }
        });
    }

    // Task 1: 1 Hz telemetry, battery calibration tick, emergency-unlock sync, & late-login desktop resync (M13)
    {
        let eng = engine.clone();
        let conn_clone = conn.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            let mut tick_count: u64 = 0;
            loop {
                interval.tick().await;
                tick_count = tick_count.wrapping_add(1);

                let (need_session_sync, desired_tp, desired_low_hz, avail_hz, emergency_fired) = {
                    let mut g = eng.lock().await;
                    g.tick_telemetry();
                    let emergency = g.flexikey.take_emergency_triggered();
                    if emergency {
                        g.cfg.flexikey.enabled = false;
                        g.persist();
                    }
                    let need_sync = g.acpi.is_some() && !g.display_session_synced && (tick_count % 3 == 0);
                    (
                        need_sync,
                        g.cfg.devices.touchpad_enabled,
                        g.cfg.low_refresh_rate_enabled,
                        g.available_refresh_hz.clone(),
                        emergency,
                    )
                };

                if emergency_fired {
                    emit_state_changed(&conn_clone).await;
                }

                // M13: Automatically resync display refresh rates, touchpad & low-refresh once user logs in
                if need_session_sync {
                    let sync_res = tokio::task::spawn_blocking(move || {
                        let probed = probe_refresh_rates_opt()?;
                        let (mut cur_hz, avail) = probed;
                        if !desired_tp {
                            let _ = set_touchpad_enabled(false, false);
                        }
                        if desired_low_hz {
                            let (hz, _verified, fresh) = apply_refresh_rate(true, &avail_hz, false);
                            cur_hz = hz;
                            return Some((cur_hz, fresh.unwrap_or(avail)));
                        }
                        Some((cur_hz, avail))
                    })
                    .await
                    .ok()
                    .flatten();

                    if let Some((cur_hz, avail)) = sync_res {
                        info!(
                            "Graphical session became active — resynced refresh rates ({cur_hz}Hz / {avail:?}), touchpad={desired_tp}, low_refresh={desired_low_hz}"
                        );
                        {
                            let mut g = eng.lock().await;
                            g.current_refresh_hz = cur_hz;
                            if !avail.is_empty() {
                                g.available_refresh_hz = avail;
                            }
                            g.display_session_synced = true;
                        }
                        emit_state_changed(&conn_clone).await;
                    }
                }
            }
        });
    }

    // Task 2: Hardware Fn Hotkey event stream reader (/dev/colorful_clevo) -> OsdTriggered + StateChanged
    if let Some(mut ev_file) = AcpiIoctlBackend::open_event_stream() {
        let (tx, mut rx) = mpsc::channel::<u32>(32);
        std::thread::spawn(move || loop {
            match AcpiIoctlBackend::read_next_event(&mut ev_file) {
                Ok(ev) => {
                    if tx.blocking_send(ev.raw_code).is_err() {
                        break;
                    }
                }
                Err(e) => {
                    warn!("Fn event stream read error: {e}");
                    std::thread::sleep(Duration::from_secs(2));
                }
            }
        });

        let eng = engine.clone();
        let conn_clone = conn.clone();
        tokio::spawn(async move {
            while let Some(raw_code) = rx.recv().await {
                let (ev_json, pending_work) = {
                    let mut g = eng.lock().await;
                    let (ev, work) = g.handle_raw_fn_event(raw_code);
                    (serde_json::to_string(&ev).ok(), work)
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
                if let Some(json) = ev_json {
                    if let Ok(iface_ref) = conn_clone
                        .object_server()
                        .interface::<_, ControlCenterDbus>(DBUS_OBJECT_PATH)
                        .await
                    {
                        let _ = ControlCenterDbus::osd_triggered(iface_ref.signal_emitter(), &json).await;
                        let _ = ControlCenterDbus::state_changed(iface_ref.signal_emitter()).await;
                    }
                }
            }
        });
    }

    // Task 4: on-demand software keyboard animation (single-zone keyboards ignore firmware effects).
    // Fully asleep while the keyboard is static/off: no CPU, no lock contention, no ACPI calls.
    {
        let (active, notify) = {
            let g = engine.lock().await;
            (g.led_anim_active.clone(), g.led_anim_notify.clone())
        };
        let eng = engine.clone();
        tokio::spawn(async move {
            loop {
                if !active.load(Ordering::Relaxed) {
                    notify.notified().await;
                    continue;
                }
                {
                    let mut g = eng.lock().await;
                    g.tick_software_led_animation();
                }
                tokio::time::sleep(Duration::from_millis(75)).await;
            }
        });
    }

    // Task 3: systemd-logind PrepareForSleep(false) listener -> automatic full restore + StateChanged
    if !args.session {
        let eng = engine.clone();
        let sys_conn = conn.clone();
        tokio::spawn(async move {
            use zbus::MatchRule;
            loop {
                let rule = MatchRule::builder()
                    .msg_type(zbus::message::Type::Signal)
                    .interface("org.freedesktop.login1.Manager")
                    .and_then(|b| b.member("PrepareForSleep"))
                    .map(|b| b.build());

                if let Ok(rule) = rule {
                    if let Ok(mut stream) =
                        zbus::MessageStream::for_match_rule(rule, &sys_conn, Some(8)).await
                    {
                        use tokio_stream_or_manual::*;
                        loop {
                            match futures_next(&mut stream).await {
                                Some(Ok(msg)) => {
                                    if let Ok(sleeping) = msg.body().deserialize::<bool>() {
                                        if sleeping {
                                            let mut g = eng.lock().await;
                                            g.led_anim_paused = true;
                                        } else {
                                            info!("System resumed from sleep — restoring persisted state");
                                            tokio::time::sleep(Duration::from_millis(800)).await;
                                            let ext = {
                                                let mut g = eng.lock().await;
                                                g.restore_persisted_state_deferred("sleep-resume")
                                            };
                                            if let Ok(outcome) =
                                                tokio::task::spawn_blocking(move || ext.run_blocking()).await
                                            {
                                                let mut g = eng.lock().await;
                                                g.apply_restore_external_outcome(outcome);
                                            }
                                            emit_state_changed(&sys_conn).await;
                                        }
                                    }
                                }
                                Some(Err(e)) => error!("logind sleep stream error: {e}"),
                                None => {
                                    warn!("logind PrepareForSleep stream closed; reconnecting in 3s");
                                    break;
                                }
                            }
                        }
                    }
                }
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        });
    }

    info!("colorful-ccd ready and serving on {DBUS_OBJECT_PATH}");

    // M12: Listen to BOTH SIGINT and SIGTERM so systemd stop/restart/upgrade runs graceful cleanup
    let mut sigterm = signal(SignalKind::terminate())?;
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {
            info!("Received SIGINT — shutting down colorful-ccd cleanly");
        }
        _ = sigterm.recv() => {
            info!("Received SIGTERM — shutting down colorful-ccd cleanly");
        }
    }

    let flex_stop = {
        let mut g = engine.lock().await;
        g.shutdown_cleanup()
    };
    if let Some(h) = flex_stop {
        let _ = tokio::task::spawn_blocking(move || h.finish()).await;
    }

    info!("colorful-ccd exited cleanly");
    Ok(())
}

mod tokio_stream_or_manual {
    use std::future::poll_fn;
    use std::pin::Pin;
    use zbus::MessageStream;

    pub async fn futures_next(stream: &mut MessageStream) -> Option<zbus::Result<zbus::Message>> {
        use zbus::export::futures_core::Stream;
        poll_fn(|cx| Pin::new(&mut *stream).poll_next(cx)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_launch_target_uid_rejects_missing_and_root_sessions() {
        assert_eq!(resolve_target_uid_from_session(None), None);

        let root_sess = GraphicalSession {
            session_id: "1".into(),
            uid: 0,
            user: "root".into(),
            session_type: "x11".into(),
            display: Some(":0".into()),
            xauthority: None,
            wayland_display: None,
            xdg_runtime_dir: None,
        };
        assert_eq!(resolve_target_uid_from_session(Some(&root_sess)), None);

        let user_sess = GraphicalSession {
            session_id: "2".into(),
            uid: 1000,
            user: "moyang".into(),
            session_type: "x11".into(),
            display: Some(":0".into()),
            xauthority: Some("/home/moyang/.Xauthority".into()),
            wayland_display: None,
            xdg_runtime_dir: Some("/run/user/1000".into()),
        };
        assert_eq!(resolve_target_uid_from_session(Some(&user_sess)), Some(1000));
    }
}
