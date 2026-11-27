//! Module 5: Energy Save schedule validator, power consumption ring buffer (W/s & W/min),
//! panel refresh rate switcher (X11 xrandr / Wayland wlr-randr / kscreen-doctor),
//! and Linux device switches (rfkill airplane mode, USB camera auth, touchpad).

use anyhow::{bail, Result};
use cc_protocol::types::{EnergySaveProfile, PowerSample};
use std::collections::VecDeque;
use std::path::Path;
use std::process::Command;
use tracing::{info, warn};

pub struct PowerHistory {
    pub per_sec: VecDeque<PowerSample>,
    pub per_min: VecDeque<PowerSample>,
    sec_accum_w: f32,
    sec_accum_cnt: u32,
}

impl Default for PowerHistory {
    fn default() -> Self {
        Self {
            per_sec: VecDeque::with_capacity(64),
            per_min: VecDeque::with_capacity(64),
            sec_accum_w: 0.0,
            sec_accum_cnt: 0,
        }
    }
}

impl PowerHistory {
    pub fn push(&mut self, timestamp_ms: u64, watts: f32, ac_online: bool) {
        if self.per_sec.len() >= 60 {
            self.per_sec.pop_front();
        }
        self.per_sec.push_back(PowerSample {
            timestamp_ms,
            watts,
            ac_online,
        });

        self.sec_accum_w += watts;
        self.sec_accum_cnt += 1;
        if self.sec_accum_cnt >= 60 {
            let avg = ((self.sec_accum_w / self.sec_accum_cnt as f32) * 10.0).round() / 10.0;
            if self.per_min.len() >= 60 {
                self.per_min.pop_front();
            }
            self.per_min.push_back(PowerSample {
                timestamp_ms,
                watts: avg,
                ac_online,
            });
            self.sec_accum_w = 0.0;
            self.sec_accum_cnt = 0;
        }
    }
}

/// Validates Clevo EnergySave schedule rules:
/// Schedules must not overlap and must have at least a 1-hour gap between them.
pub fn validate_energy_save_profile(p: &EnergySaveProfile) -> Result<()> {
    if p.schedule1_enabled && p.schedule1_start_hour >= p.schedule1_end_hour {
        bail!("时间段 1 的结束时间必须晚于开始时间");
    }
    if p.schedule2_enabled && p.schedule2_start_hour >= p.schedule2_end_hour {
        bail!("时间段 2 的结束时间必须晚于开始时间");
    }
    if p.schedule1_enabled && p.schedule2_enabled {
        let gap_ok = (p.schedule1_end_hour + 1 <= p.schedule2_start_hour)
            || (p.schedule2_end_hour + 1 <= p.schedule1_start_hour);
        if !gap_ok {
            bail!("两个避峰供电时间段不可重叠，且至少需间隔 1 小时");
        }
    }
    if !p.battery_auto && p.discharge_limit_pct >= p.charge_limit_pct {
        bail!("放电停止电量必须低于充电上限电量");
    }
    Ok(())
}

/// Detect active X11 `DISPLAY` and `XAUTHORITY` even when running as root systemd daemon.
fn detect_x11_env() -> Option<(String, String)> {
    let env_disp = std::env::var("DISPLAY").ok().filter(|s| !s.is_empty());
    let env_xauth = std::env::var("XAUTHORITY").ok().filter(|s| !s.is_empty());
    if let (Some(d), Some(x)) = (&env_disp, &env_xauth) {
        if Path::new(x).exists() {
            return Some((d.clone(), x.clone()));
        }
    }

    let display = if let Some(d) = env_disp {
        d
    } else if Path::new("/tmp/.X11-unix/X0").exists() {
        ":0".to_string()
    } else {
        return None;
    };

    if let Some(x) = env_xauth {
        if Path::new(&x).exists() {
            return Some((display, x));
        }
    }

    if let Ok(entries) = std::fs::read_dir("/home") {
        for entry in entries.flatten() {
            let candidate = entry.path().join(".Xauthority");
            if candidate.exists() {
                return Some((display, candidate.to_string_lossy().into_owned()));
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir("/run/user") {
        for entry in entries.flatten() {
            let candidate = entry.path().join("gdm/Xauthority");
            if candidate.exists() {
                return Some((display, candidate.to_string_lossy().into_owned()));
            }
        }
    }
    None
}

pub(crate) fn x11_cmd(program: &str) -> Command {
    let mut cmd = Command::new(program);
    if let Some((disp, xauth)) = detect_x11_env() {
        cmd.env("DISPLAY", disp).env("XAUTHORITY", xauth);
    }
    cmd
}

/// Find active laptop panel output name (`eDP*` / `LVDS*`, or connected primary like `DP-0` on dGPU-direct),
/// along with its current mode (e.g. `1920x1080`), current refresh rate, and `(rounded_hz, raw_rate_token)` pairs.
fn find_panel_xrandr_output() -> Option<(String, String, u32, Vec<(u32, String)>)> {
    let out = x11_cmd("xrandr").arg("--query").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let txt = String::from_utf8_lossy(&out.stdout);
    struct OutputInfo {
        name: String,
        is_primary: bool,
        current_mode: String,
        fallback_mode: String,
        current: u32,
        rates: Vec<(u32, String)>,
    }

    let mut outputs: Vec<OutputInfo> = Vec::new();
    let mut cur: Option<OutputInfo> = None;

    for line in txt.lines() {
        if !line.starts_with(' ') {
            if let Some(done) = cur.take() {
                outputs.push(done);
            }
            let mut cols = line.split_whitespace();
            let name = cols.next().unwrap_or_default();
            let status = cols.next().unwrap_or_default();
            if status == "connected" && !name.is_empty() {
                cur = Some(OutputInfo {
                    name: name.to_string(),
                    is_primary: line.contains(" primary"),
                    current_mode: String::new(),
                    fallback_mode: String::new(),
                    current: 60,
                    rates: Vec::new(),
                });
            }
            continue;
        }

        if let Some(ref mut info) = cur {
            let mut tokens = line.split_whitespace();
            let Some(mode_name) = tokens.next() else {
                continue;
            };
            if info.fallback_mode.is_empty() {
                info.fallback_mode = mode_name.to_string();
            }
            let line_has_active = line.contains('*');
            if line_has_active && info.current_mode.is_empty() {
                info.current_mode = mode_name.to_string();
            }
            // Only collect refresh rates from the active resolution (or all lines if none active yet)
            if !info.current_mode.is_empty() && info.current_mode != mode_name {
                continue;
            }
            for tok in tokens {
                let clean = tok.trim_end_matches(&['*', '+'][..]);
                if let Ok(hz_f) = clean.parse::<f32>() {
                    let hz = hz_f.round() as u32;
                    if (30..=360).contains(&hz) {
                        if tok.contains('*') {
                            info.current = hz;
                            info.current_mode = mode_name.to_string();
                        }
                        if !info.rates.iter().any(|(r, _)| *r == hz) {
                            info.rates.push((hz, clean.to_string()));
                        }
                    }
                }
            }
        }
    }
    if let Some(done) = cur.take() {
        outputs.push(done);
    }

    let chosen = outputs
        .iter()
        .find(|o| (o.name.starts_with("eDP") || o.name.starts_with("LVDS")) && !o.rates.is_empty())
        .or_else(|| outputs.iter().find(|o| o.is_primary && !o.rates.is_empty()))
        .or_else(|| outputs.iter().find(|o| !o.rates.is_empty()))?;

    let mut rates = chosen.rates.clone();
    rates.sort_by_key(|(hz, _)| *hz);
    let mode = if chosen.current_mode.is_empty() {
        chosen.fallback_mode.clone()
    } else {
        chosen.current_mode.clone()
    };
    Some((chosen.name.clone(), mode, chosen.current, rates))
}

/// Probe panel refresh rates via xrandr (best-effort)
pub fn probe_refresh_rates() -> (u32, Vec<u32>) {
    if let Some((_name, _mode, current, rates)) = find_panel_xrandr_output() {
        return (current, rates.into_iter().map(|(hz, _)| hz).collect());
    }
    (144, vec![60, 144])
}

/// Switch built-in panel refresh rate (low = min available Hz, high = max available Hz)
pub fn apply_refresh_rate(low_refresh: bool, available: &[u32], mock_mode: bool) -> (u32, bool) {
    let min_hz = *available.iter().min().unwrap_or(&60);
    let max_hz = *available.iter().max().unwrap_or(&144);
    let target = if low_refresh { min_hz } else { max_hz };

    if mock_mode {
        return (target, true);
    }

    let probed = find_panel_xrandr_output();
    let (out_name, cur_mode, rate_token) = if let Some((name, mode, _cur, rates)) = probed {
        let tok = rates
            .iter()
            .find(|(hz, _)| *hz == target)
            .map(|(_, s)| s.clone())
            .unwrap_or_else(|| target.to_string());
        (name, mode, tok)
    } else {
        ("eDP-1".to_string(), "1920x1080".to_string(), target.to_string())
    };

    // Try xrandr (X11) with explicit --mode + --rate so NVIDIA & Intel drivers apply the change
    let mut cmd = x11_cmd("xrandr");
    cmd.args(["--output", &out_name]);
    if !cur_mode.is_empty() {
        cmd.args(["--mode", &cur_mode]);
    }
    cmd.args(["--rate", &rate_token]);
    if let Ok(out) = cmd.status() {
        if out.success() {
            let verified = find_panel_xrandr_output()
                .map(|(_, _, new_cur, _)| new_cur == target)
                .unwrap_or(true);
            info!("Switched {out_name} ({cur_mode}) refresh rate to {rate_token}Hz via xrandr (verified={verified})");
            return (target, verified);
        }
    }
    // Try wlr-randr (wlroots/Hyprland/Sway)
    if let Ok(out) = Command::new("wlr-randr")
        .args(["--output", &out_name, "--mode", &format!("{cur_mode}@{target}Hz")])
        .status()
    {
        if out.success() {
            info!("Switched {out_name} refresh rate to {target}Hz via wlr-randr");
            return (target, true);
        }
    }
    warn!("Refresh rate switch requires active X11/Wayland session display access; target={target}Hz recorded");
    (target, false)
}

/// Toggle Touchpad via `xinput` (matches devices containing "touchpad")
pub fn set_touchpad_enabled(enable: bool, mock_mode: bool) -> bool {
    if mock_mode {
        return true;
    }
    let Ok(out) = x11_cmd("xinput").args(["list", "--name-only"]).output() else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let action = if enable { "enable" } else { "disable" };
    let mut toggled = false;
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        // xinput prepends '∼ ' (U+223C) to disabled/floating devices in `--name-only`
        let name = line.trim().trim_start_matches(['∼', '~']).trim();
        if name.to_lowercase().contains("touchpad") {
            if let Ok(st) = x11_cmd("xinput").args([action, name]).status() {
                if st.success() {
                    info!("Set touchpad '{name}' -> {action}");
                    toggled = true;
                }
            }
        }
    }
    toggled
}

/// Toggle Airplane Mode via `rfkill`
pub fn set_airplane_mode(enable: bool, mock_mode: bool) {
    if mock_mode {
        return;
    }
    let arg = if enable { "block" } else { "unblock" };
    let _ = Command::new("rfkill").args([arg, "all"]).status();
}

/// Toggle USB integrated webcam authorization via sysfs `/sys/bus/usb/devices/*/authorized`
pub fn set_camera_enabled(enable: bool, mock_mode: bool) {
    if mock_mode {
        return;
    }
    if let Ok(entries) = std::fs::read_dir("/sys/bus/usb/devices") {
        for entry in entries.flatten() {
            let p = entry.path();
            let prod = std::fs::read_to_string(p.join("product"))
                .unwrap_or_default()
                .to_lowercase();
            if prod.contains("camera") || prod.contains("webcam") || prod.contains("chicony") || prod.contains("bison") {
                let auth_path = p.join("authorized");
                if auth_path.exists() {
                    let _ = std::fs::write(&auth_path, if enable { "1" } else { "0" });
                    info!("Set USB camera {} authorized={}", prod.trim(), enable);
                }
            }
        }
    }
}
