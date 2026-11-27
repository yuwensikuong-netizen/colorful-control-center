mod backend;
mod config;
mod dbus_service;

use crate::backend::acpi_ioctl::AcpiIoctlBackend;
use crate::backend::ControlCenterEngine;
use crate::config::default_config_path;
use crate::dbus_service::ControlCenterDbus;
use anyhow::Result;
use cc_protocol::{DBUS_OBJECT_PATH, DBUS_SERVICE_NAME};
use clap::Parser;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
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

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();
    let env_force = std::env::var("COLORFUL_FORCE_WRITE").map(|v| v == "1").unwrap_or(false);
    let cfg_path = args.config.unwrap_or_else(default_config_path);

    let engine = Arc::new(Mutex::new(ControlCenterEngine::init(
        cfg_path,
        args.mock,
        args.force_write || env_force,
    )));

    let svc = ControlCenterDbus {
        engine: engine.clone(),
    };

    let conn = if args.session {
        info!("Binding to Session D-Bus as {DBUS_SERVICE_NAME}");
        Builder::session()?
            .name(DBUS_SERVICE_NAME)?
            .serve_at(DBUS_OBJECT_PATH, svc)?
            .build()
            .await?
    } else {
        info!("Binding to System D-Bus as {DBUS_SERVICE_NAME}");
        Builder::system()?
            .name(DBUS_SERVICE_NAME)?
            .serve_at(DBUS_OBJECT_PATH, svc)?
            .build()
            .await?
    };

    // Task 1: 1 Hz telemetry, power consumption ring buffer & battery calibration tick
    {
        let eng = engine.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            loop {
                interval.tick().await;
                let mut g = eng.lock().await;
                g.tick_telemetry();
            }
        });
    }

    // Task 2: Hardware Fn Hotkey event stream reader (/dev/colorful_clevo) -> D-Bus OsdTriggered signal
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
                let ev_json = {
                    let mut g = eng.lock().await;
                    let ev = g.handle_raw_fn_event(raw_code);
                    serde_json::to_string(&ev).ok()
                };
                if let Some(json) = ev_json {
                    if let Ok(iface_ref) = conn_clone
                        .object_server()
                        .interface::<_, ControlCenterDbus>(DBUS_OBJECT_PATH)
                        .await
                    {
                        let _ = ControlCenterDbus::osd_triggered(iface_ref.signal_emitter(), &json).await;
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

    // Task 3: systemd-logind PrepareForSleep(false) listener -> automatic RGB/Fan/Charge restore on wake
    if !args.session {
        let eng = engine.clone();
        let sys_conn = conn.clone();
        tokio::spawn(async move {
            use zbus::MatchRule;
            let rule = MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .interface("org.freedesktop.login1.Manager")
                .and_then(|b| b.member("PrepareForSleep"))
                .map(|b| b.build());

            if let Ok(rule) = rule {
                if let Ok(mut stream) = zbus::MessageStream::for_match_rule(rule, &sys_conn, Some(8)).await {
                    use tokio_stream_or_manual::*;
                    let _ = &mut stream;
                    // Poll stream directly via futures/zbus MessageStream
                    loop {
                        match futures_next(&mut stream).await {
                            Some(Ok(msg)) => {
                                if let Ok(sleeping) = msg.body().deserialize::<bool>() {
                                    if sleeping {
                                        let mut g = eng.lock().await;
                                        g.led_anim_paused = true;
                                    }
                                    if !sleeping {
                                        info!("System resumed from sleep — restoring RGB/Fan/Power/Charge state");
                                        tokio::time::sleep(Duration::from_millis(800)).await;
                                        let mut g = eng.lock().await;
                                        g.restore_persisted_state("sleep-resume");
                                    }
                                }
                            }
                            Some(Err(e)) => error!("logind sleep stream error: {e}"),
                            None => break,
                        }
                    }
                }
            }
        });
    }

    info!("colorful-ccd ready and serving on {DBUS_OBJECT_PATH}");
    tokio::signal::ctrl_c().await?;
    info!("Shutting down colorful-ccd");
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
