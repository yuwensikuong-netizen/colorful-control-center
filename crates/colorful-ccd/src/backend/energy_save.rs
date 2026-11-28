//! Module 5: Energy Save schedule validator, power consumption ring buffer (W/s & W/min),
//! dynamic `loginctl` graphical session detection (X11 xrandr / Wayland wlr-randr & kscreen-doctor),
//! and Linux device switches (rfkill airplane mode, USB camera auth, xinput touchpad with readback).

use anyhow::{bail, Result};
use cc_protocol::types::{EnergySaveProfile, PowerSample};
use std::collections::{HashMap, VecDeque};
use std::ffi::CStr;
use std::path::{Path, PathBuf};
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
/// Schedules must be within valid hour bounds, not overlap, and have at least a 1-hour gap between them.
pub fn validate_energy_save_profile(p: &EnergySaveProfile) -> Result<()> {
    if p.schedule1_enabled {
        if p.schedule1_start_hour > 23 || p.schedule1_end_hour > 24 {
            bail!("时间段 1 的小时设置超出有效范围（0–23 时）");
        }
        if p.schedule1_start_hour >= p.schedule1_end_hour {
            bail!("时间段 1 的结束时间必须晚于开始时间");
        }
    }
    if p.schedule2_enabled {
        if p.schedule2_start_hour > 23 || p.schedule2_end_hour > 24 {
            bail!("时间段 2 的小时设置超出有效范围（0–23 时）");
        }
        if p.schedule2_start_hour >= p.schedule2_end_hour {
            bail!("时间段 2 的结束时间必须晚于开始时间");
        }
    }
    if p.schedule1_enabled && p.schedule2_enabled {
        let gap_ok = p
            .schedule1_end_hour
            .checked_add(1)
            .is_some_and(|e| e <= p.schedule2_start_hour)
            || p.schedule2_end_hour
                .checked_add(1)
                .is_some_and(|e| e <= p.schedule1_start_hour);
        if !gap_ok {
            bail!("两个避峰供电时间段不可重叠，且至少需间隔 1 小时");
        }
    }
    if !p.battery_auto && p.discharge_limit_pct >= p.charge_limit_pct {
        bail!("放电停止电量必须低于充电上限电量");
    }
    Ok(())
}

/* ============================================================================
 * Dynamic Graphical Session Detection via `loginctl` (never parses private systemd files)
 * ============================================================================ */

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphicalSession {
    pub session_id: String,
    pub uid: u32,
    pub user: String,
    pub session_type: String, // "x11" | "wayland"
    pub display: Option<String>,
    pub xauthority: Option<String>,
    pub wayland_display: Option<String>,
    pub xdg_runtime_dir: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct LoginctlSessionProps {
    pub session_type: String,
    pub state: String,
    pub active: bool,
    pub remote: bool,
    pub display: Option<String>,
    pub uid: Option<u32>,
    pub user: String,
    pub class: String,
}

pub(crate) fn parse_loginctl_list_sessions(output: &str) -> Vec<String> {
    output
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .filter(|id| !id.is_empty())
        .map(|id| id.to_string())
        .collect()
}

pub(crate) fn parse_loginctl_show_session(output: &str) -> LoginctlSessionProps {
    let mut map: HashMap<&str, &str> = HashMap::new();
    for line in output.lines() {
        if let Some((k, v)) = line.split_once('=') {
            map.insert(k.trim(), v.trim());
        }
    }
    LoginctlSessionProps {
        session_type: map.get("Type").copied().unwrap_or_default().to_lowercase(),
        state: map.get("State").copied().unwrap_or_default().to_lowercase(),
        active: map.get("Active").copied().unwrap_or_default().eq_ignore_ascii_case("yes"),
        remote: map.get("Remote").copied().unwrap_or_default().eq_ignore_ascii_case("yes"),
        display: map
            .get("Display")
            .copied()
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string()),
        uid: map.get("User").and_then(|s| s.parse::<u32>().ok()),
        user: map.get("Name").copied().unwrap_or_default().to_string(),
        class: map.get("Class").copied().unwrap_or_default().to_lowercase(),
    }
}

fn home_dir_for_uid(uid: u32) -> Option<PathBuf> {
    unsafe {
        let pw = libc::getpwuid(uid);
        if pw.is_null() || (*pw).pw_dir.is_null() {
            return None;
        }
        let s = CStr::from_ptr((*pw).pw_dir).to_string_lossy().into_owned();
        if s.is_empty() { None } else { Some(PathBuf::from(s)) }
    }
}

fn find_xauthority_for_session(uid: u32, display: Option<&str>) -> Option<String> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(home) = home_dir_for_uid(uid) {
        candidates.push(home.join(".Xauthority"));
    }
    let runtime_dir = PathBuf::from(format!("/run/user/{uid}"));
    candidates.push(runtime_dir.join("gdm/Xauthority"));
    if let Ok(entries) = std::fs::read_dir(&runtime_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("xauth") || name.starts_with(".mutter-Xwaylandauth") || name == "Xauthority" {
                candidates.push(entry.path());
            }
        }
    }
    if let Some(disp) = display {
        candidates.push(PathBuf::from(format!("/var/run/lightdm/root/{disp}")));
    }
    for cand in candidates {
        if cand.exists() {
            return Some(cand.to_string_lossy().into_owned());
        }
    }
    None
}

fn find_wayland_socket_for_uid(uid: u32) -> Option<(String, String)> {
    let runtime_dir = format!("/run/user/{uid}");
    let rt_path = Path::new(&runtime_dir);
    if !rt_path.exists() {
        return None;
    }
    let preferred = rt_path.join("wayland-0");
    if preferred.exists() {
        return Some((runtime_dir, "wayland-0".to_string()));
    }
    if let Ok(entries) = std::fs::read_dir(rt_path) {
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|e| {
                let n = e.file_name().to_string_lossy().to_string();
                if n.starts_with("wayland-") && !n.ends_with(".lock") {
                    Some(n)
                } else {
                    None
                }
            })
            .collect();
        names.sort();
        if let Some(first) = names.into_iter().next() {
            return Some((runtime_dir, first));
        }
    }
    None
}

/// Detect the active local graphical session via `loginctl list-sessions` + `loginctl show-session`.
pub fn detect_active_graphical_session() -> Option<GraphicalSession> {
    // 1. Query systemd-logind via official CLI (never parse /run/systemd/sessions/*)
    if let Ok(list_out) = Command::new("loginctl")
        .args(["list-sessions", "--no-legend"])
        .output()
    {
        if list_out.status.success() {
            let ids = parse_loginctl_list_sessions(&String::from_utf8_lossy(&list_out.stdout));
            let mut best: Option<(u8, GraphicalSession)> = None;

            for id in ids {
                let Ok(show_out) = Command::new("loginctl")
                    .args([
                        "show-session",
                        &id,
                        "-p",
                        "Type",
                        "-p",
                        "State",
                        "-p",
                        "Active",
                        "-p",
                        "Remote",
                        "-p",
                        "Display",
                        "-p",
                        "User",
                        "-p",
                        "Name",
                        "-p",
                        "Class",
                    ])
                    .output()
                else {
                    continue;
                };
                if !show_out.status.success() {
                    continue;
                }
                let props = parse_loginctl_show_session(&String::from_utf8_lossy(&show_out.stdout));
                if props.remote {
                    continue;
                }
                if props.session_type != "x11" && props.session_type != "wayland" {
                    continue;
                }
                if !props.active && props.state != "active" {
                    continue;
                }
                let Some(uid) = props.uid else {
                    continue;
                };
                // Skip greeter sessions unless nothing else is available; prefer real user sessions
                let is_greeter = props.class == "greeter"
                    || matches!(props.user.as_str(), "gdm" | "lightdm" | "sddm");
                let score = match (props.active, !is_greeter, uid >= 1000) {
                    (true, true, true) => 4,
                    (true, true, false) => 3,
                    (false, true, true) => 2,
                    _ => 1,
                };

                let xauthority = find_xauthority_for_session(uid, props.display.as_deref());
                let (xdg_runtime_dir, wayland_display) = if props.session_type == "wayland" {
                    match find_wayland_socket_for_uid(uid) {
                        Some((rt, wd)) => (Some(rt), Some(wd)),
                        None => (Some(format!("/run/user/{uid}")), None),
                    }
                } else {
                    (Some(format!("/run/user/{uid}")), None)
                };

                let sess = GraphicalSession {
                    session_id: id,
                    uid,
                    user: props.user,
                    session_type: props.session_type,
                    display: props.display,
                    xauthority,
                    wayland_display,
                    xdg_runtime_dir,
                };
                if best.as_ref().map(|(s, _)| score > *s).unwrap_or(true) {
                    best = Some((score, sess));
                }
            }

            if let Some((_, sess)) = best {
                // Only accept a greeter session if we actually have a usable display/wayland socket
                if sess.display.is_some() || sess.wayland_display.is_some() {
                    return Some(sess);
                }
            }
        }
    }

    // 2. Fallback to current process environment only when explicitly set (e.g. --session testing)
    let env_disp = std::env::var("DISPLAY").ok().filter(|s| !s.is_empty());
    let env_xauth = std::env::var("XAUTHORITY")
        .ok()
        .filter(|s| !s.is_empty() && Path::new(s).exists());
    let env_wl = std::env::var("WAYLAND_DISPLAY").ok().filter(|s| !s.is_empty());
    let env_rt = std::env::var("XDG_RUNTIME_DIR").ok().filter(|s| !s.is_empty());
    if env_disp.is_some() || env_wl.is_some() {
        let session_type = if env_wl.is_some() { "wayland" } else { "x11" }.to_string();
        let uid = unsafe { libc::geteuid() };
        return Some(GraphicalSession {
            session_id: "env".into(),
            uid,
            user: std::env::var("USER").unwrap_or_default(),
            session_type,
            display: env_disp,
            xauthority: env_xauth,
            wayland_display: env_wl,
            xdg_runtime_dir: env_rt,
        });
    }
    None
}

pub(crate) fn x11_cmd(program: &str) -> Command {
    let mut cmd = Command::new(program);
    if let Some(sess) = detect_active_graphical_session() {
        if let Some(disp) = sess.display {
            cmd.env("DISPLAY", disp);
        }
        if let Some(xauth) = sess.xauthority {
            cmd.env("XAUTHORITY", xauth);
        }
    }
    cmd
}

fn x11_cmd_for_session(program: &str, sess: &GraphicalSession) -> Option<Command> {
    let disp = sess.display.as_deref()?;
    let mut cmd = Command::new(program);
    cmd.env("DISPLAY", disp);
    if let Some(ref xauth) = sess.xauthority {
        cmd.env("XAUTHORITY", xauth);
    }
    Some(cmd)
}

fn wayland_cmd_for_session(program: &str, sess: &GraphicalSession) -> Option<Command> {
    let wl = sess.wayland_display.as_deref()?;
    let rt = sess.xdg_runtime_dir.as_deref()?;
    let mut cmd = Command::new(program);
    cmd.env("WAYLAND_DISPLAY", wl).env("XDG_RUNTIME_DIR", rt);
    Some(cmd)
}

/* ============================================================================
 * Refresh Rate Probing & Switching (X11 xrandr / Wayland wlr-randr & kscreen-doctor)
 * ============================================================================ */

pub(crate) fn parse_xrandr_query(txt: &str) -> Option<(String, String, u32, Vec<(u32, String)>)> {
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

fn find_panel_xrandr_output(sess: &GraphicalSession) -> Option<(String, String, u32, Vec<(u32, String)>)> {
    let mut cmd = x11_cmd_for_session("xrandr", sess)?;
    let out = cmd.arg("--query").output().ok()?;
    if !out.status.success() {
        return None;
    }
    parse_xrandr_query(&String::from_utf8_lossy(&out.stdout))
}

fn find_panel_wlr_randr_output(sess: &GraphicalSession) -> Option<(String, String, u32, Vec<u32>)> {
    let mut cmd = wayland_cmd_for_session("wlr-randr", sess)?;
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let txt = String::from_utf8_lossy(&out.stdout);
    let mut cur_name = String::new();
    let mut best_name = String::new();
    let mut cur_mode = String::new();
    let mut current_hz = 0u32;
    let mut rates: Vec<u32> = Vec::new();

    for line in txt.lines() {
        if !line.starts_with(' ') && !line.trim().is_empty() {
            if !best_name.is_empty() && !rates.is_empty() {
                break;
            }
            cur_name = line.split_whitespace().next().unwrap_or_default().to_string();
            cur_mode.clear();
            current_hz = 0;
            rates.clear();
            continue;
        }
        let trimmed = line.trim();
        // Example: "1920x1080 px, 144.001007 Hz (preferred, current)"
        if trimmed.contains(" px, ") && trimmed.contains(" Hz") {
            let parts: Vec<&str> = trimmed.split_whitespace().collect();
            if parts.len() >= 4 {
                let res = parts[0];
                let hz_str = parts[2];
                if let Ok(hz_f) = hz_str.parse::<f32>() {
                    let hz = hz_f.round() as u32;
                    if trimmed.contains("current") {
                        cur_mode = res.to_string();
                        current_hz = hz;
                        best_name = cur_name.clone();
                    }
                    if cur_mode.is_empty() || cur_mode == res {
                        if (30..=360).contains(&hz) && !rates.contains(&hz) {
                            rates.push(hz);
                        }
                    }
                }
            }
        }
    }
    if best_name.is_empty() || cur_mode.is_empty() || rates.is_empty() {
        return None;
    }
    rates.sort_unstable();
    Some((best_name, cur_mode, current_hz, rates))
}

/// Probe panel refresh rates from the active local graphical session.
/// Returns `None` when no graphical session is logged in yet (e.g. early boot).
pub fn probe_refresh_rates_opt() -> Option<(u32, Vec<u32>)> {
    let sess = detect_active_graphical_session()?;
    if sess.session_type == "x11" || sess.display.is_some() {
        if let Some((_name, _mode, current, rates)) = find_panel_xrandr_output(&sess) {
            return Some((current, rates.into_iter().map(|(hz, _)| hz).collect()));
        }
    }
    if sess.session_type == "wayland" {
        if let Some((_name, _mode, current, rates)) = find_panel_wlr_randr_output(&sess) {
            return Some((current, rates));
        }
    }
    None
}

/// Switch built-in panel refresh rate (low = min available Hz, high = max available Hz).
/// Returns `(effective_or_target_hz, verified, freshly_probed_available_rates)`.
pub fn apply_refresh_rate(
    low_refresh: bool,
    available: &[u32],
    mock_mode: bool,
) -> (u32, bool, Option<Vec<u32>>) {
    let fallback_min = *available.iter().min().unwrap_or(&60);
    let fallback_max = *available.iter().max().unwrap_or(&144);
    let fallback_target = if low_refresh { fallback_min } else { fallback_max };

    if mock_mode {
        return (fallback_target, true, None);
    }

    let Some(sess) = detect_active_graphical_session() else {
        warn!("No active local graphical session via loginctl; cannot switch refresh rate yet");
        return (fallback_target, false, None);
    };

    // 1. X11 path (xrandr) — never hardcodes "eDP-1"; requires real connected output from xrandr --query
    if sess.session_type == "x11" || sess.display.is_some() {
        if let Some((out_name, cur_mode, _cur, rates)) = find_panel_xrandr_output(&sess) {
            let hz_list: Vec<u32> = rates.iter().map(|(hz, _)| *hz).collect();
            let target = if low_refresh {
                *hz_list.iter().min().unwrap_or(&fallback_min)
            } else {
                *hz_list.iter().max().unwrap_or(&fallback_max)
            };
            let rate_token = rates
                .iter()
                .find(|(hz, _)| *hz == target)
                .map(|(_, s)| s.clone())
                .unwrap_or_else(|| target.to_string());

            if let Some(mut cmd) = x11_cmd_for_session("xrandr", &sess) {
                cmd.args(["--output", &out_name]);
                if !cur_mode.is_empty() {
                    cmd.args(["--mode", &cur_mode]);
                }
                cmd.args(["--rate", &rate_token]);
                if let Ok(st) = cmd.status() {
                    if st.success() {
                        let verified = find_panel_xrandr_output(&sess)
                            .map(|(_, _, new_cur, _)| new_cur == target)
                            .unwrap_or(false);
                        info!(
                            "Switched {out_name} ({cur_mode}) refresh rate to {rate_token}Hz via xrandr (verified={verified})"
                        );
                        return (target, verified, Some(hz_list));
                    }
                }
            }
        }
    }

    // 2. Wayland wlroots path (wlr-randr with WAYLAND_DISPLAY & XDG_RUNTIME_DIR injected)
    if sess.session_type == "wayland" {
        if let Some((out_name, cur_mode, _cur, hz_list)) = find_panel_wlr_randr_output(&sess) {
            let target = if low_refresh {
                *hz_list.iter().min().unwrap_or(&fallback_min)
            } else {
                *hz_list.iter().max().unwrap_or(&fallback_max)
            };
            if let Some(mut cmd) = wayland_cmd_for_session("wlr-randr", &sess) {
                if let Ok(st) = cmd
                    .args(["--output", &out_name, "--mode", &format!("{cur_mode}@{target}Hz")])
                    .status()
                {
                    if st.success() {
                        let verified = find_panel_wlr_randr_output(&sess)
                            .map(|(_, _, new_cur, _)| new_cur == target)
                            .unwrap_or(false);
                        info!(
                            "Switched {out_name} ({cur_mode}) refresh rate to {target}Hz via wlr-randr (verified={verified})"
                        );
                        return (target, verified, Some(hz_list));
                    }
                }
            }
        }
    }

    warn!(
        "Refresh rate switch failed for session {} ({}); target={fallback_target}Hz recorded without verification",
        sess.session_id, sess.session_type
    );
    (fallback_target, false, None)
}

/* ============================================================================
 * Touchpad (`xinput` + `list-props` readback), Airplane (`rfkill`), Camera (USB sysfs)
 * ============================================================================ */

pub(crate) fn parse_xinput_device_enabled(props_output: &str) -> Option<bool> {
    for line in props_output.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("Device Enabled (") {
            if let Some((_, val)) = trimmed.rsplit_once(':') {
                match val.trim() {
                    "1" => return Some(true),
                    "0" => return Some(false),
                    _ => {}
                }
            }
        }
    }
    None
}

/// Toggle Touchpad via `xinput` and verify with `xinput list-props` readback.
/// Returns `true` ONLY when at least one touchpad was toggled AND readback matches `enable`.
pub fn set_touchpad_enabled(enable: bool, mock_mode: bool) -> bool {
    if mock_mode {
        return true;
    }
    let Some(sess) = detect_active_graphical_session() else {
        warn!("Touchpad xinput toggle skipped: no active graphical session via loginctl");
        return false;
    };
    if sess.session_type != "x11" {
        warn!("Touchpad xinput toggle not supported natively on Wayland session {}", sess.session_id);
        return false;
    }
    let Some(mut list_cmd) = x11_cmd_for_session("xinput", &sess) else {
        return false;
    };
    let Ok(out) = list_cmd.args(["list", "--name-only"]).output() else {
        return false;
    };
    if !out.status.success() {
        return false;
    }

    let action = if enable { "enable" } else { "disable" };
    let mut found = 0usize;
    let mut verified_count = 0usize;

    for line in String::from_utf8_lossy(&out.stdout).lines() {
        // xinput prepends '∼ ' (U+223C) to disabled/floating devices in `--name-only`
        let name = line.trim().trim_start_matches(['∼', '~']).trim();
        if !name.to_lowercase().contains("touchpad") {
            continue;
        }
        found += 1;
        let Some(mut set_cmd) = x11_cmd_for_session("xinput", &sess) else {
            continue;
        };
        match set_cmd.args([action, name]).status() {
            Ok(st) if st.success() => {
                // Read back actual `Device Enabled` property
                let rb = x11_cmd_for_session("xinput", &sess)
                    .and_then(|mut c| c.args(["list-props", name]).output().ok())
                    .filter(|o| o.status.success())
                    .and_then(|o| parse_xinput_device_enabled(&String::from_utf8_lossy(&o.stdout)));
                if rb == Some(enable) {
                    info!("Set touchpad '{name}' -> {action} (verified via list-props)");
                    verified_count += 1;
                } else {
                    warn!("Touchpad '{name}' readback mismatch after {action}: got {rb:?}");
                }
            }
            Ok(st) => warn!("xinput {action} '{name}' exited with {st}"),
            Err(e) => warn!("Failed to execute xinput {action} '{name}': {e}"),
        }
    }

    found > 0 && verified_count == found
}

/// Toggle Airplane Mode via `rfkill` and return whether the command succeeded.
pub fn set_airplane_mode(enable: bool, mock_mode: bool) -> bool {
    if mock_mode {
        return true;
    }
    let arg = if enable { "block" } else { "unblock" };
    match Command::new("rfkill").args([arg, "all"]).status() {
        Ok(st) if st.success() => true,
        Ok(st) => {
            warn!("rfkill {arg} all exited with status {st}");
            false
        }
        Err(e) => {
            warn!("Failed to run rfkill {arg} all: {e}");
            false
        }
    }
}

/// Toggle USB integrated webcam authorization via sysfs `/sys/bus/usb/devices/*/authorized`.
/// Returns `true` if at least one matching camera device was updated and read back matching `enable`.
pub fn set_camera_enabled(enable: bool, mock_mode: bool) -> bool {
    if mock_mode {
        return true;
    }
    let target = if enable { "1" } else { "0" };
    let mut matched = 0usize;
    let mut verified = 0usize;

    if let Ok(entries) = std::fs::read_dir("/sys/bus/usb/devices") {
        for entry in entries.flatten() {
            let p = entry.path();
            let prod = std::fs::read_to_string(p.join("product"))
                .unwrap_or_default()
                .to_lowercase();
            if prod.contains("camera")
                || prod.contains("webcam")
                || prod.contains("chicony")
                || prod.contains("bison")
            {
                let auth_path = p.join("authorized");
                if auth_path.exists() {
                    matched += 1;
                    match std::fs::write(&auth_path, target) {
                        Ok(()) => {
                            let rb = std::fs::read_to_string(&auth_path)
                                .map(|s| s.trim() == target)
                                .unwrap_or(false);
                            if rb {
                                verified += 1;
                                info!("Set USB camera {} authorized={} (verified)", prod.trim(), enable);
                            } else {
                                warn!("USB camera {} authorized readback mismatch", prod.trim());
                            }
                        }
                        Err(e) => warn!("Failed to write {}: {e}", auth_path.display()),
                    }
                }
            }
        }
    }
    matched > 0 && verified == matched
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_energy_save_handles_u8_max_without_overflow() {
        let mut p = EnergySaveProfile::default();
        p.schedule1_enabled = true;
        p.schedule1_start_hour = 0;
        p.schedule1_end_hour = u8::MAX;
        p.schedule2_enabled = true;
        p.schedule2_start_hour = 1;
        p.schedule2_end_hour = u8::MAX;
        assert!(validate_energy_save_profile(&p).is_err());

        p.schedule2_start_hour = u8::MAX;
        assert!(validate_energy_save_profile(&p).is_err());
    }

    #[test]
    fn validate_energy_save_enforces_one_hour_gap() {
        let mut p = EnergySaveProfile::default();
        p.schedule1_enabled = true;
        p.schedule1_start_hour = 8;
        p.schedule1_end_hour = 12;
        p.schedule2_enabled = true;
        p.schedule2_start_hour = 13;
        p.schedule2_end_hour = 17;
        assert!(validate_energy_save_profile(&p).is_ok());

        p.schedule2_start_hour = 12;
        assert!(validate_energy_save_profile(&p).is_err());

        p.schedule1_start_hour = 15;
        p.schedule1_end_hour = 18;
        p.schedule2_start_hour = 8;
        p.schedule2_end_hour = 14;
        assert!(validate_energy_save_profile(&p).is_ok());
    }

    #[test]
    fn parse_loginctl_outputs_correctly() {
        let list = "  2 1000 moyang seat0 tty7\n c1  112 lightdm seat0\n";
        assert_eq!(parse_loginctl_list_sessions(list), vec!["2", "c1"]);

        let show = "Type=x11\nState=active\nActive=yes\nRemote=no\nDisplay=:1\nUser=1000\nName=moyang\nClass=user\n";
        let props = parse_loginctl_show_session(show);
        assert_eq!(props.session_type, "x11");
        assert!(props.active);
        assert!(!props.remote);
        assert_eq!(props.display.as_deref(), Some(":1"));
        assert_eq!(props.uid, Some(1000));
        assert_eq!(props.user, "moyang");
    }

    #[test]
    fn parse_xrandr_detects_dp0_on_dgpu_direct() {
        let sample = "\
Screen 0: minimum 8 x 8, current 1920 x 1080, maximum 32767 x 32767
DP-0 connected primary 1920x1080+0+0 (normal left inverted right x axis y axis) 344mm x 194mm
   1920x1080    144.00*+  60.00 +
HDMI-0 disconnected (normal left inverted right x axis y axis)
";
        let (name, mode, cur, rates) = parse_xrandr_query(sample).unwrap();
        assert_eq!(name, "DP-0");
        assert_eq!(mode, "1920x1080");
        assert_eq!(cur, 144);
        assert_eq!(rates, vec![(60, "60.00".into()), (144, "144.00".into())]);
    }

    #[test]
    fn parse_xinput_device_enabled_property() {
        let enabled_txt = "\
Device 'FTCS1000:01 2808:0101 Touchpad':
\tDevice Enabled (147):   1
\tCoordinate Transformation Matrix (149): 1.0, 0.0, 0.0
";
        assert_eq!(parse_xinput_device_enabled(enabled_txt), Some(true));

        let disabled_txt = "\tDevice Enabled (147):\t0\n";
        assert_eq!(parse_xinput_device_enabled(disabled_txt), Some(false));
        assert_eq!(parse_xinput_device_enabled("unrelated output"), None);
    }
}
