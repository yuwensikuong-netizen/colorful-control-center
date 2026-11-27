//! `colorful-cc-ctl` - Full-featured CLI client talking to `colorful-ccd` over D-Bus.

use anyhow::{Context, Result};
use cc_protocol::types::*;
use cc_protocol::{DBUS_INTERFACE_NAME, DBUS_OBJECT_PATH, DBUS_SERVICE_NAME};
use clap::{Parser, Subcommand};
use zbus::{Connection, Proxy};

#[derive(Parser, Debug)]
#[command(
    name = "colorful-cc-ctl",
    version,
    about = "七彩虹笔记本控制中心 Linux 命令行客户端 (Colorful Control Center CLI)"
)]
struct Cli {
    /// Connect to Session D-Bus instead of System D-Bus
    #[arg(long)]
    session: bool,

    /// Output raw JSON
    #[arg(long)]
    json: bool,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Show complete system & hardware status
    Status,
    /// Set power mode: quiet | powersaving | entertainment | performance
    Power { mode: String },
    /// Set GPU MUX mode (requires reboot): hybrid | discrete | integrated
    GpuMux { mode: String },
    /// Set fan mode: auto | max | silent | maxq | custom | turbo
    FanMode { mode: String },
    /// Set fan speed offset (0..100%)
    FanOffset { percent: u8 },
    /// Trigger Anti-Dust fan cleaning cycle
    Antidust,
    /// Set keyboard backlight color & brightness (e.g. kbd --color 00A8FF --brightness 4 --effect static)
    Kbd {
        #[arg(long, default_value = "00A8FF")]
        color: String,
        #[arg(long, default_value_t = 4)]
        brightness: u8,
        #[arg(long, default_value = "static")]
        effect: String,
        #[arg(long)]
        off: bool,
    },
    /// Configure battery FlexiCharger limits (e.g. battery-limit --enable --start 70 --stop 80)
    BatteryLimit {
        #[arg(long)]
        enable: bool,
        #[arg(long, default_value_t = 70)]
        start: u8,
        #[arg(long, default_value_t = 80)]
        stop: u8,
    },
    /// Toggle low panel refresh rate for battery life
    LowRefresh {
        #[arg(long)]
        enable: bool,
    },
    /// Trigger a test Fn hotkey OSD event (e.g. 143=Fan Max, 57=RGB Cycle)
    TestOsd { event_id: u32 },
    /// Set Intel RAPL CPU power limits (PL1 / PL2 in Watts)
    CpuPower {
        #[arg(long)]
        pl1: u32,
        #[arg(long)]
        pl2: u32,
        #[arg(long, default_value_t = 28)]
        tau: u32,
    },
    /// Set NVIDIA GPU core/vram clock offset (MHz)
    GpuOc {
        #[arg(long, allow_hyphen_values = true)]
        core: i32,
        #[arg(long, allow_hyphen_values = true)]
        vram: i32,
    },
    /// Check & repair NVIDIA Dynamic Boost (nvidia-powerd)
    FixDynamicBoost,
}

fn parse_hex_rgb(s: &str) -> RgbColor {
    let h = s.trim_start_matches('#');
    if h.len() == 6 {
        let r = u8::from_str_radix(&h[0..2], 16).unwrap_or(0);
        let g = u8::from_str_radix(&h[2..4], 16).unwrap_or(168);
        let b = u8::from_str_radix(&h[4..6], 16).unwrap_or(255);
        RgbColor::new(r, g, b)
    } else {
        RgbColor::COLORFUL_BLUE
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let conn = if cli.session {
        Connection::session().await?
    } else {
        match Connection::system().await {
            Ok(c) => c,
            Err(_) => Connection::session().await?,
        }
    };

    let proxy = Proxy::new(&conn, DBUS_SERVICE_NAME, DBUS_OBJECT_PATH, DBUS_INTERFACE_NAME)
        .await
        .context("Failed to connect to colorful-ccd D-Bus service (is colorful-ccd running?)")?;

    match cli.cmd {
        Cmd::Status => {
            let raw: String = proxy.call("GetFullState", &()).await?;
            if cli.json {
                println!("{raw}");
            } else {
                let st: FullControlCenterState = serde_json::from_str(&raw)?;
                println!("=== 七彩虹控制中心 (Colorful Control Center Linux) ===");
                println!("机型: {} {} ({})", st.capabilities.dmi_vendor, st.capabilities.dmi_product, st.capabilities.backend_mode);
                println!("CPU : {} | {:.1}°C | {} MHz | {:.1}W | 占用 {:.1}%",
                    st.capabilities.cpu_model, st.telemetry.cpu_temp_c, st.telemetry.cpu_freq_mhz,
                    st.telemetry.cpu_power_w, st.telemetry.cpu_usage_pct);
                println!("GPU : {} | {:.1}°C | {} MHz | {:.1}W | 占用 {:.1}%",
                    st.capabilities.gpu_model, st.telemetry.gpu_temp_c, st.telemetry.gpu_core_mhz,
                    st.telemetry.gpu_power_w, st.telemetry.gpu_usage_pct);
                println!("风扇: CPU {} RPM ({}%) | GPU {} RPM ({}%) | 模式 {:?}",
                    st.telemetry.fan_cpu_rpm, st.telemetry.fan_cpu_duty_pct,
                    st.telemetry.fan_gpu1_rpm, st.telemetry.fan_gpu1_duty_pct, st.fan.mode);
                println!("电源: 模式 {:?} | 显卡输出 {:?} | 电池 {}% (健康 {}%, 充电阈值 {}%-{}%)",
                    st.power_mode, st.gpu_mux_mode, st.battery.capacity_pct, st.battery.health_pct,
                    st.battery.charge_start_pct, st.battery.charge_stop_pct);
                println!("灯效: {:?} | 亮度 {}/4 | 颜色 #{:02X}{:02X}{:02X}",
                    st.keyboard_led.effect, st.keyboard_led.brightness,
                    st.keyboard_led.left.r, st.keyboard_led.left.g, st.keyboard_led.left.b);
            }
        }
        Cmd::Power { mode } => {
            let m = match mode.to_lowercase().as_str() {
                "quiet" | "0" => 0u8,
                "powersaving" | "power_saving" | "1" => 1u8,
                "performance" | "perf" | "2" => 2u8,
                _ => 3u8,
            };
            let res: String = proxy.call("SetPowerMode", &(m,)).await?;
            println!("{res}");
        }
        Cmd::GpuMux { mode } => {
            let m = match mode.to_lowercase().as_str() {
                "discrete" | "dgpu" | "1" => 1u8,
                "integrated" | "igpu" | "2" => 2u8,
                _ => 0u8,
            };
            let res: String = proxy.call("SetGpuMuxMode", &(m,)).await?;
            println!("{res}");
        }
        Cmd::FanMode { mode } => {
            let m = match mode.to_lowercase().as_str() {
                "max" | "1" => 1u8,
                "silent" | "3" => 3u8,
                "maxq" | "5" => 5u8,
                "custom" | "6" => 6u8,
                "turbo" | "7" => 7u8,
                _ => 0u8,
            };
            let res: String = proxy.call("SetFanMode", &(m,)).await?;
            println!("{res}");
        }
        Cmd::FanOffset { percent } => {
            let res: String = proxy.call("SetFanOffset", &(percent,)).await?;
            println!("{res}");
        }
        Cmd::Antidust => {
            let res: String = proxy.call("RunAntidustNow", &()).await?;
            println!("{res}");
        }
        Cmd::Kbd { color, brightness, effect, off } => {
            let raw: String = proxy.call("GetFullState", &()).await?;
            let st: FullControlCenterState = serde_json::from_str(&raw)?;
            let mut led = st.keyboard_led;
            let c = parse_hex_rgb(&color);
            led.enabled = !off;
            led.brightness = if off { 0 } else { brightness.min(4) };
            led.left = c;
            led.mid = c;
            led.right = c;
            led.effect = match effect.to_lowercase().as_str() {
                "breath" => LedEffect::Breath,
                "cycle" => LedEffect::Cycle,
                "wave" => LedEffect::Wave,
                "dance" => LedEffect::Dance,
                "tempo" => LedEffect::Tempo,
                "flash" => LedEffect::Flash,
                "random" => LedEffect::Random,
                "ripple" => LedEffect::Ripple,
                _ => LedEffect::Static,
            };
            let payload = serde_json::to_string(&led)?;
            let res: String = proxy.call("SetKeyboardLed", &(payload,)).await?;
            println!("{res}");
        }
        Cmd::BatteryLimit { enable, start, stop } => {
            let res: String = proxy
                .call("SetChargeLimits", &(enable, "custom".to_string(), start, stop))
                .await?;
            println!("{res}");
        }
        Cmd::LowRefresh { enable } => {
            let res: String = proxy.call("SetLowRefreshRate", &(enable,)).await?;
            println!("{res}");
        }
        Cmd::TestOsd { event_id } => {
            let res: String = proxy.call("TriggerTestFnEvent", &(event_id,)).await?;
            println!("{res}");
        }
        Cmd::CpuPower { pl1, pl2, tau } => {
            let raw: String = proxy.call("GetFullState", &()).await?;
            let st: FullControlCenterState = serde_json::from_str(&raw)?;
            let req = serde_json::json!({
                "pl1_w": pl1,
                "pl2_w": pl2,
                "tau_s": tau,
                "turbo_enabled": st.cpu_oc.turbo_enabled,
                "freq_limit_mhz": st.cpu_oc.freq_limit_mhz,
                "epp_preference": st.cpu_oc.epp_preference,
                "core_voltage_offset_mv": st.cpu_oc.core_voltage_offset_mv,
                "cache_voltage_offset_mv": st.cpu_oc.cache_voltage_offset_mv,
                "igpu_voltage_offset_mv": st.cpu_oc.igpu_voltage_offset_mv,
                "risk_acknowledged": true
            });
            let res: String = proxy.call("ApplyCpuOc", &(req.to_string(),)).await?;
            println!("{res}");
        }
        Cmd::GpuOc { core, vram } => {
            let res: String = proxy.call("ApplyGpuOc", &(core, vram, true)).await?;
            println!("{res}");
        }
        Cmd::FixDynamicBoost => {
            let res: String = proxy.call("FixGpuDynamicBoost", &()).await?;
            println!("{res}");
        }
    }
    Ok(())
}
