//! `colorful-cc-ctl` - Full-featured CLI client talking to `colorful-ccd` over D-Bus.
//! N5: Strictly rejects unknown parameters (no silent fallback to defaults) and verifies
//! `WriteVerifyResult.ok` with non-zero exit on failure.

use anyhow::{bail, Context, Result};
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
    /// Set GPU MUX mode (1-based, requires reboot): integrated(1) | discrete(2) | hybrid(3) | dds(4)
    GpuMux { mode: String },
    /// Clear GPU MUX reboot error banner
    ClearMuxError,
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

fn parse_power_mode(s: &str) -> Result<u8> {
    match s.trim().to_lowercase().as_str() {
        "quiet" | "0" => Ok(0),
        "powersaving" | "power_saving" | "power-saving" | "1" => Ok(1),
        "performance" | "perf" | "2" => Ok(2),
        "entertainment" | "balanced" | "3" => Ok(3),
        other => bail!(
            "未知的性能模式 '{other}'；可选值：quiet(0) | powersaving(1) | performance(2) | entertainment(3)"
        ),
    }
}

/// 1-based GPU MUX mode parser matching DSDT PK04(0x15/0x16) & `GpuMuxMode`.
fn parse_gpu_mux_mode(s: &str) -> Result<u8> {
    match s.trim().to_lowercase().as_str() {
        "integrated" | "igpu" | "uma" | "1" => Ok(GpuMuxMode::Integrated.to_bios_code()),
        "discrete" | "dgpu" | "2" => Ok(GpuMuxMode::Discrete.to_bios_code()),
        "hybrid" | "ms_hybrid" | "mshybrid" | "3" => Ok(GpuMuxMode::MsHybrid.to_bios_code()),
        "dds" | "4" => Ok(GpuMuxMode::Dds.to_bios_code()),
        other => bail!(
            "未知的显卡输出模式 '{other}'；可选值（1-based）：integrated(1) | discrete(2) | hybrid(3) | dds(4)"
        ),
    }
}

fn parse_fan_mode(s: &str) -> Result<u8> {
    match s.trim().to_lowercase().as_str() {
        "auto" | "0" => Ok(0),
        "max" | "1" => Ok(1),
        "silent" | "3" => Ok(3),
        "maxq" | "max_q" | "max-q" | "5" => Ok(5),
        "custom" | "6" => Ok(6),
        "turbo" | "7" => Ok(7),
        other => bail!(
            "未知的风扇模式 '{other}'；可选值：auto(0) | max(1) | silent(3) | maxq(5) | custom(6) | turbo(7)"
        ),
    }
}

fn parse_led_effect(s: &str) -> Result<LedEffect> {
    match s.trim().to_lowercase().as_str() {
        "static" => Ok(LedEffect::Static),
        "breath" => Ok(LedEffect::Breath),
        "cycle" => Ok(LedEffect::Cycle),
        "wave" => Ok(LedEffect::Wave),
        "dance" => Ok(LedEffect::Dance),
        "tempo" => Ok(LedEffect::Tempo),
        "flash" => Ok(LedEffect::Flash),
        "random" => Ok(LedEffect::Random),
        "ripple" => Ok(LedEffect::Ripple),
        "scan" => Ok(LedEffect::Scan),
        "snake" => Ok(LedEffect::Snake),
        "blink" => Ok(LedEffect::Blink),
        "reactive" => Ok(LedEffect::Reactive),
        "meteor" => Ok(LedEffect::Meteor),
        other => bail!(
            "未知的键盘灯效 '{other}'；可选值：static | breath | cycle | wave | dance | tempo | flash | random | ripple | scan | snake | blink | reactive | meteor"
        ),
    }
}

fn parse_hex_rgb(s: &str) -> Result<RgbColor> {
    let h = s.trim().trim_start_matches('#');
    if h.len() != 6 || !h.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!("无效的十六进制颜色 '{s}'；请使用 6 位十六进制格式（例如 00A8FF 或 #FF00D2）");
    }
    let r = u8::from_str_radix(&h[0..2], 16)?;
    let g = u8::from_str_radix(&h[2..4], 16)?;
    let b = u8::from_str_radix(&h[4..6], 16)?;
    Ok(RgbColor::new(r, g, b))
}

fn check_write_result(raw: &str) -> Result<WriteVerifyResult> {
    let parsed: WriteVerifyResult = serde_json::from_str(raw)
        .with_context(|| format!("后端返回非标准 WriteVerifyResult JSON: {raw}"))?;
    if !parsed.ok {
        bail!("操作失败：{}", parsed.message);
    }
    Ok(parsed)
}

fn print_and_check_write(raw: &str) -> Result<()> {
    println!("{raw}");
    let _ = check_write_result(raw)?;
    Ok(())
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
                println!(
                    "机型: {} {} ({})",
                    st.capabilities.dmi_vendor,
                    st.capabilities.dmi_product,
                    st.capabilities.backend_mode
                );
                println!(
                    "CPU : {} | {:.1}°C | {} MHz | {:.1}W | 占用 {:.1}%",
                    st.capabilities.cpu_model,
                    st.telemetry.cpu_temp_c,
                    st.telemetry.cpu_freq_mhz,
                    st.telemetry.cpu_power_w,
                    st.telemetry.cpu_usage_pct
                );
                println!(
                    "GPU : {} | {:.1}°C | {} MHz | {:.1}W | 占用 {:.1}%",
                    st.capabilities.gpu_model,
                    st.telemetry.gpu_temp_c,
                    st.telemetry.gpu_core_mhz,
                    st.telemetry.gpu_power_w,
                    st.telemetry.gpu_usage_pct
                );
                println!(
                    "风扇: CPU {} RPM ({}%) | GPU {} RPM ({}%) | 模式 {:?}",
                    st.telemetry.fan_cpu_rpm,
                    st.telemetry.fan_cpu_duty_pct,
                    st.telemetry.fan_gpu1_rpm,
                    st.telemetry.fan_gpu1_duty_pct,
                    st.fan.mode
                );
                let cycle_str = if st.battery.cycle_count_known {
                    format!("{}次", st.battery.cycle_count)
                } else {
                    "未知".into()
                };
                println!(
                    "电源: 模式 {:?} | 显卡输出 {:?} (待生效 {:?}) | 电池 {}% (健康 {}%, 循环 {}, 充电阈值 {}%-{}%)",
                    st.power_mode,
                    st.gpu_mux_mode,
                    st.pending_gpu_mux_mode,
                    st.battery.capacity_pct,
                    st.battery.health_pct,
                    cycle_str,
                    st.battery.charge_start_pct,
                    st.battery.charge_stop_pct
                );
                if let Some(ref err) = st.gpu_mux_error {
                    println!("警告: {err}");
                }
                println!(
                    "灯效: {:?} | 亮度 {}/4 | 颜色 #{:02X}{:02X}{:02X}",
                    st.keyboard_led.effect,
                    st.keyboard_led.brightness,
                    st.keyboard_led.left.r,
                    st.keyboard_led.left.g,
                    st.keyboard_led.left.b
                );
            }
        }
        Cmd::Power { mode } => {
            let m = parse_power_mode(&mode)?;
            let res: String = proxy.call("SetPowerMode", &(m,)).await?;
            print_and_check_write(&res)?;
        }
        Cmd::GpuMux { mode } => {
            let m = parse_gpu_mux_mode(&mode)?;
            let res: String = proxy.call("SetGpuMuxMode", &(m,)).await?;
            print_and_check_write(&res)?;
        }
        Cmd::ClearMuxError => {
            let res: String = proxy.call("ClearGpuMuxError", &()).await?;
            print_and_check_write(&res)?;
        }
        Cmd::FanMode { mode } => {
            let m = parse_fan_mode(&mode)?;
            let res: String = proxy.call("SetFanMode", &(m,)).await?;
            print_and_check_write(&res)?;
        }
        Cmd::FanOffset { percent } => {
            if percent > 100 {
                bail!("风扇偏移百分比超出范围：{percent}（合法范围 0..=100）");
            }
            let res: String = proxy.call("SetFanOffset", &(percent,)).await?;
            print_and_check_write(&res)?;
        }
        Cmd::Antidust => {
            let res: String = proxy.call("RunAntidustNow", &()).await?;
            print_and_check_write(&res)?;
        }
        Cmd::Kbd {
            color,
            brightness,
            effect,
            off,
        } => {
            if brightness > 4 {
                bail!("键盘亮度超出范围：{brightness}（合法范围 0..=4）");
            }
            let c = parse_hex_rgb(&color)?;
            let eff = parse_led_effect(&effect)?;
            let raw: String = proxy.call("GetFullState", &()).await?;
            let st: FullControlCenterState = serde_json::from_str(&raw)?;
            let mut led = st.keyboard_led;
            led.enabled = !off;
            led.brightness = if off { 0 } else { brightness };
            led.left = c;
            led.mid = c;
            led.right = c;
            led.effect = eff;
            let payload = serde_json::to_string(&led)?;
            let res: String = proxy.call("SetKeyboardLed", &(payload,)).await?;
            print_and_check_write(&res)?;
        }
        Cmd::BatteryLimit { enable, start, stop } => {
            let res: String = proxy
                .call("SetChargeLimits", &(enable, "custom".to_string(), start, stop))
                .await?;
            print_and_check_write(&res)?;
        }
        Cmd::LowRefresh { enable } => {
            let res: String = proxy.call("SetLowRefreshRate", &(enable,)).await?;
            print_and_check_write(&res)?;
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
            print_and_check_write(&res)?;
        }
        Cmd::GpuOc { core, vram } => {
            let res: String = proxy.call("ApplyGpuOc", &(core, vram, true)).await?;
            print_and_check_write(&res)?;
        }
        Cmd::FixDynamicBoost => {
            let res: String = proxy.call("FixGpuDynamicBoost", &()).await?;
            print_and_check_write(&res)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_mux_parser_is_1_based_and_rejects_invalid() {
        assert_eq!(parse_gpu_mux_mode("integrated").unwrap(), 1);
        assert_eq!(parse_gpu_mux_mode("1").unwrap(), 1);
        assert_eq!(parse_gpu_mux_mode("discrete").unwrap(), 2);
        assert_eq!(parse_gpu_mux_mode("2").unwrap(), 2);
        assert_eq!(parse_gpu_mux_mode("hybrid").unwrap(), 3);
        assert_eq!(parse_gpu_mux_mode("ms_hybrid").unwrap(), 3);
        assert_eq!(parse_gpu_mux_mode("3").unwrap(), 3);
        assert_eq!(parse_gpu_mux_mode("dds").unwrap(), 4);
        assert_eq!(parse_gpu_mux_mode("4").unwrap(), 4);

        assert!(parse_gpu_mux_mode("0").is_err());
        assert!(parse_gpu_mux_mode("5").is_err());
        assert!(parse_gpu_mux_mode("hybird").is_err());
    }

    #[test]
    fn parsers_reject_unknown_arguments_instead_of_silent_fallback() {
        assert_eq!(parse_power_mode("performance").unwrap(), 2);
        assert!(parse_power_mode("perfomance").is_err());

        assert_eq!(parse_fan_mode("turbo").unwrap(), 7);
        assert!(parse_fan_mode("trubo").is_err());

        assert_eq!(parse_led_effect("breath").unwrap(), LedEffect::Breath);
        assert!(parse_led_effect("rainbow_invalid").is_err());

        assert_eq!(parse_hex_rgb("#00A8FF").unwrap(), RgbColor::new(0, 168, 255));
        assert!(parse_hex_rgb("GGGGGG").is_err());
        assert!(parse_hex_rgb("123").is_err());
    }

    #[test]
    fn check_write_result_fails_when_ok_is_false() {
        let ok_json = serde_json::to_string(&WriteVerifyResult {
            ok: true,
            verified: false,
            message: "已暂存".into(),
            readback_value: None,
        })
        .unwrap();
        assert!(check_write_result(&ok_json).is_ok());

        let fail_json = serde_json::to_string(&WriteVerifyResult {
            ok: false,
            verified: false,
            message: "写保护拦截".into(),
            readback_value: None,
        })
        .unwrap();
        assert!(check_write_result(&fail_json).is_err());
    }
}
