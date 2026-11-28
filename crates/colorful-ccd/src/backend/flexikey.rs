//! Module 7: Flexikey Macro, Key Remapping, Text Injection & Keystroke Heatmap Engine.
//! Uses Linux kernel `evdev` + `/dev/uinput` with `libc::poll` + self-pipe instant wakeup
//! and a separate interruptible macro playback thread so long macros never stall keyboard reads.
//! Security (B2): `KeyAction::LaunchApp` NEVER executes shell commands as root; instead it sends
//! the command over a channel for D-Bus `LaunchAppRequested` broadcast to the unprivileged desktop session.

use cc_protocol::types::{FlexikeyProfile, FlexikeyState, KeyAction, MacroStep};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::io::AsRawFd;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc as std_mpsc, Arc, Mutex,
};
use std::thread;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;
use tracing::{info, warn};

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const SYN_REPORT: u16 = 0x00;

const UI_SET_EVBIT: libc::c_ulong = 0x4004_5564;
const UI_SET_KEYBIT: libc::c_ulong = 0x4004_5565;
const UI_DEV_CREATE: libc::c_ulong = 0x5501;
const UI_DEV_DESTROY: libc::c_ulong = 0x5502;
const EVIOCGRAB: libc::c_ulong = 0x4004_4590;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct InputEvent {
    tv_sec: libc::time_t,
    tv_usec: libc::suseconds_t,
    type_: u16,
    code: u16,
    value: i32,
}

#[repr(C)]
struct UinputUserDev {
    name: [u8; 80],
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
    ff_effects_max: u32,
    absmax: [i32; 64],
    absmin: [i32; 64],
    absfuzz: [i32; 64],
    absflat: [i32; 64],
}

enum MacroJob {
    Text(String),
    Recorded { steps: Vec<MacroStep>, enable_delay: bool },
    Stop,
}

/// Handle returned when stopping the Flexikey worker so callers can `join()` OUTSIDE the global Mutex.
pub struct FlexikeyStopHandle {
    stop_flag: Arc<AtomicBool>,
    wake_write_fd: libc::c_int,
    worker: thread::JoinHandle<()>,
}

impl FlexikeyStopHandle {
    pub fn finish(self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        unsafe {
            let b: u8 = 1;
            let _ = libc::write(self.wake_write_fd, &b as *const u8 as *const libc::c_void, 1);
        }
        let _ = self.worker.join();
        unsafe {
            libc::close(self.wake_write_fd);
        }
    }
}

pub fn key_name_to_code(name: &str) -> Option<u16> {
    let code = match name.to_uppercase().as_str() {
        "KEY_ESC" | "ESC" => 1,
        "KEY_1" | "1" => 2, "KEY_2" | "2" => 3, "KEY_3" | "3" => 4, "KEY_4" | "4" => 5,
        "KEY_5" | "5" => 6, "KEY_6" | "6" => 7, "KEY_7" | "7" => 8, "KEY_8" | "8" => 9,
        "KEY_9" | "9" => 10, "KEY_0" | "0" => 11, "KEY_MINUS" | "-" => 12, "KEY_EQUAL" | "=" => 13,
        "KEY_BACKSPACE" | "BACKSPACE" => 14, "KEY_TAB" | "TAB" => 15,
        "KEY_Q" | "Q" => 16, "KEY_W" | "W" => 17, "KEY_E" | "E" => 18, "KEY_R" | "R" => 19,
        "KEY_T" | "T" => 20, "KEY_Y" | "Y" => 21, "KEY_U" | "U" => 22, "KEY_I" | "I" => 23,
        "KEY_O" | "O" => 24, "KEY_P" | "P" => 25, "KEY_LEFTBRACE" | "[" => 26, "KEY_RIGHTBRACE" | "]" => 27,
        "KEY_ENTER" | "ENTER" => 28, "KEY_LEFTCTRL" | "LCTRL" => 29, "KEY_RIGHTCTRL" | "RCTRL" => 97,
        "KEY_A" | "A" => 30, "KEY_S" | "S" => 31, "KEY_D" | "D" => 32, "KEY_F" | "F" => 33,
        "KEY_G" | "G" => 34, "KEY_H" | "H" => 35, "KEY_J" | "J" => 36, "KEY_K" | "K" => 37,
        "KEY_L" | "L" => 38, "KEY_SEMICOLON" | ";" => 39, "KEY_APOSTROPHE" | "'" => 40, "KEY_GRAVE" | "`" => 41,
        "KEY_LEFTSHIFT" | "LSHIFT" => 42, "KEY_BACKSLASH" | "\\" => 43,
        "KEY_Z" | "Z" => 44, "KEY_X" | "X" => 45, "KEY_C" | "C" => 46, "KEY_V" | "V" => 47,
        "KEY_B" | "B" => 48, "KEY_N" | "N" => 49, "KEY_M" | "M" => 50, "KEY_COMMA" | "," => 51,
        "KEY_DOT" | "." => 52, "KEY_SLASH" | "/" => 53, "KEY_RIGHTSHIFT" | "RSHIFT" => 54,
        "KEY_LEFTALT" | "LALT" => 56, "KEY_RIGHTALT" | "RALT" => 100,
        "KEY_SPACE" | "SPACE" | " " => 57, "KEY_CAPSLOCK" | "CAPS" => 58,
        "KEY_F1" | "F1" => 59, "KEY_F2" | "F2" => 60, "KEY_F3" | "F3" => 61, "KEY_F4" | "F4" => 62,
        "KEY_F5" | "F5" => 63, "KEY_F6" | "F6" => 64, "KEY_F7" | "F7" => 65, "KEY_F8" | "F8" => 66,
        "KEY_F9" | "F9" => 67, "KEY_F10" | "F10" => 68, "KEY_F11" | "F11" => 87, "KEY_F12" | "F12" => 88,
        "KEY_HOME" | "HOME" => 102, "KEY_UP" | "UP" => 103, "KEY_PAGEUP" | "PAGEUP" => 104,
        "KEY_LEFT" | "LEFT" => 105, "KEY_RIGHT" | "RIGHT" => 106, "KEY_END" | "END" => 107,
        "KEY_DOWN" | "DOWN" => 108, "KEY_PAGEDOWN" | "PAGEDOWN" => 109,
        "KEY_INSERT" | "INSERT" => 110, "KEY_DELETE" | "DELETE" => 111,
        "KEY_LEFTMETA" | "LWIN" | "SUPER" => 125, "KEY_RIGHTMETA" | "RWIN" => 126,
        "BTN_LEFT" => 0x110, "BTN_RIGHT" => 0x111, "BTN_MIDDLE" => 0x112, "BTN_SIDE" => 0x113, "BTN_EXTRA" => 0x114,
        _ => return None,
    };
    Some(code)
}

pub fn code_to_key_name(code: u16) -> String {
    match code {
        1 => "ESC", 2 => "1", 3 => "2", 4 => "3", 5 => "4", 6 => "5", 7 => "6", 8 => "7", 9 => "8", 10 => "9", 11 => "0",
        12 => "-", 13 => "=", 14 => "BACKSPACE", 15 => "TAB",
        16 => "Q", 17 => "W", 18 => "E", 19 => "R", 20 => "T", 21 => "Y", 22 => "U", 23 => "I", 24 => "O", 25 => "P",
        26 => "[", 27 => "]", 28 => "ENTER", 29 => "LCTRL", 97 => "RCTRL",
        30 => "A", 31 => "S", 32 => "D", 33 => "F", 34 => "G", 35 => "H", 36 => "J", 37 => "K", 38 => "L",
        39 => ";", 40 => "'", 41 => "`", 42 => "LSHIFT", 43 => "\\",
        44 => "Z", 45 => "X", 46 => "C", 47 => "V", 48 => "B", 49 => "N", 50 => "M",
        51 => ",", 52 => ".", 53 => "/", 54 => "RSHIFT",
        56 => "LALT", 100 => "RALT", 57 => "SPACE", 58 => "CAPS",
        59 => "F1", 60 => "F2", 61 => "F3", 62 => "F4", 63 => "F5", 64 => "F6",
        65 => "F7", 66 => "F8", 67 => "F9", 68 => "F10", 87 => "F11", 88 => "F12",
        102 => "HOME", 103 => "UP", 104 => "PAGEUP", 105 => "LEFT", 106 => "RIGHT",
        107 => "END", 108 => "DOWN", 109 => "PAGEDOWN", 110 => "INSERT", 111 => "DELETE",
        125 => "LWIN", 126 => "RWIN",
        _ => return format!("KEY_{code}"),
    }
    .to_string()
}

fn emit_event_shared(uinput: &Arc<Mutex<File>>, type_: u16, code: u16, value: i32) {
    let ev = InputEvent {
        tv_sec: 0,
        tv_usec: 0,
        type_,
        code,
        value,
    };
    let bytes = unsafe {
        std::slice::from_raw_parts(&ev as *const _ as *const u8, std::mem::size_of::<InputEvent>())
    };
    if let Ok(mut f) = uinput.lock() {
        let _ = f.write_all(bytes);
    }
}

fn emit_key_click_shared(uinput: &Arc<Mutex<File>>, code: u16) {
    emit_event_shared(uinput, EV_KEY, code, 1);
    emit_event_shared(uinput, EV_SYN, SYN_REPORT, 0);
    emit_event_shared(uinput, EV_KEY, code, 0);
    emit_event_shared(uinput, EV_SYN, SYN_REPORT, 0);
}

fn create_virtual_uinput() -> Option<File> {
    let mut f = OpenOptions::new().write(true).open("/dev/uinput").ok()?;
    let fd = f.as_raw_fd();
    unsafe {
        libc::ioctl(fd, UI_SET_EVBIT, EV_KEY as libc::c_int);
        libc::ioctl(fd, UI_SET_EVBIT, EV_SYN as libc::c_int);
        for code in 1..248 {
            libc::ioctl(fd, UI_SET_KEYBIT, code as libc::c_int);
        }
        for btn in 0x110..=0x117 {
            libc::ioctl(fd, UI_SET_KEYBIT, btn as libc::c_int);
        }
    }
    let mut udev = UinputUserDev {
        name: [0; 80],
        bustype: 0x03, // BUS_USB
        vendor: 0x048D,
        product: 0xCC30,
        version: 1,
        ff_effects_max: 0,
        absmax: [0; 64],
        absmin: [0; 64],
        absfuzz: [0; 64],
        absflat: [0; 64],
    };
    let label = b"Colorful Flexikey Virtual Input";
    udev.name[..label.len()].copy_from_slice(label);
    let bytes = unsafe {
        std::slice::from_raw_parts(&udev as *const _ as *const u8, std::mem::size_of::<UinputUserDev>())
    };
    if f.write_all(bytes).is_err() {
        return None;
    }
    if unsafe { libc::ioctl(fd, UI_DEV_CREATE) } < 0 {
        return None;
    }
    Some(f)
}

fn find_internal_keyboard_evdev() -> Option<String> {
    let entries = fs::read_dir("/sys/class/input").ok()?;
    let mut fallback: Option<String> = None;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with("event") {
            continue;
        }
        let dev_name = fs::read_to_string(entry.path().join("device/name"))
            .unwrap_or_default()
            .to_lowercase();
        if dev_name.contains("flexikey") || dev_name.contains("hotkey") {
            continue;
        }
        if dev_name.contains("at translated set 2 keyboard") {
            return Some(format!("/dev/input/{name}"));
        }
        if dev_name.contains("keyboard") && fallback.is_none() {
            fallback = Some(format!("/dev/input/{name}"));
        }
    }
    fallback
}

/// Sleep in small interruptible slices so stopping Flexikey never stalls up to 5 seconds.
fn interruptible_sleep(ms: u64, stop: &AtomicBool) -> bool {
    let mut remaining = ms;
    while remaining > 0 {
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        let chunk = remaining.min(20);
        thread::sleep(Duration::from_millis(chunk));
        remaining -= chunk;
    }
    !stop.load(Ordering::Relaxed)
}

fn create_wake_pipe() -> Option<(libc::c_int, libc::c_int)> {
    let mut fds = [0 as libc::c_int; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } < 0 {
        return None;
    }
    unsafe {
        for fd in fds {
            let fl = libc::fcntl(fd, libc::F_GETFL);
            libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
            let fd_fl = libc::fcntl(fd, libc::F_GETFD);
            libc::fcntl(fd, libc::F_SETFD, fd_fl | libc::FD_CLOEXEC);
        }
    }
    Some((fds[0], fds[1]))
}

pub struct FlexikeyEngine {
    stop_flag: Arc<AtomicBool>,
    worker_active: Arc<AtomicBool>,
    emergency_triggered: Arc<AtomicBool>,
    pub shared_state: Arc<Mutex<FlexikeyState>>,
    pub disable_left_win: Arc<AtomicBool>,
    launch_tx: Option<UnboundedSender<String>>,
    wake_write_fd: Option<libc::c_int>,
    worker: Option<thread::JoinHandle<()>>,
    mock_mode: bool,
}

impl FlexikeyEngine {
    pub fn new(
        initial: FlexikeyState,
        mock_mode: bool,
        launch_tx: Option<UnboundedSender<String>>,
    ) -> Self {
        Self {
            stop_flag: Arc::new(AtomicBool::new(false)),
            worker_active: Arc::new(AtomicBool::new(false)),
            emergency_triggered: Arc::new(AtomicBool::new(false)),
            shared_state: Arc::new(Mutex::new(initial)),
            disable_left_win: Arc::new(AtomicBool::new(false)),
            launch_tx,
            wake_write_fd: None,
            worker: None,
            mock_mode,
        }
    }

    /// True if the evdev->uinput worker is actually running (or mock mode is enabled).
    pub fn is_hook_active(&self) -> bool {
        if self.mock_mode {
            self.shared_state.lock().map(|g| g.enabled).unwrap_or(false)
        } else {
            self.worker_active.load(Ordering::Relaxed)
        }
    }

    /// Returns `true` once if the emergency unlock chord fired, allowing the daemon to persist `enabled=false`.
    pub fn take_emergency_triggered(&self) -> bool {
        self.emergency_triggered.swap(false, Ordering::SeqCst)
    }

    /// Reap a finished worker handle (e.g. after emergency unlock or device disconnect) without blocking.
    fn reap_finished_worker(&mut self) -> Option<FlexikeyStopHandle> {
        if let Some(ref h) = self.worker {
            if h.is_finished() {
                return self.detach_worker_for_stop();
            }
        }
        None
    }

    /// Update Flexikey state and return an optional `FlexikeyStopHandle` that the caller MUST finish
    /// OUTSIDE the global `Mutex<ControlCenterEngine>` so `join()` never blocks under lock.
    pub fn update_state_detached(
        &mut self,
        mut next: FlexikeyState,
        disable_left_win: bool,
    ) -> Option<FlexikeyStopHandle> {
        if next.profiles.len() > 12 {
            next.profiles.truncate(12);
        }
        if next.profiles.is_empty() {
            next.profiles.push(FlexikeyProfile {
                name: "Default Gaming".into(),
                bindings: Vec::new(),
            });
        }
        if next.active_profile_idx >= next.profiles.len() {
            next.active_profile_idx = 0;
        }

        let mut stop_handle = self.reap_finished_worker();

        let should_run = next.enabled || disable_left_win;
        self.disable_left_win.store(disable_left_win, Ordering::Relaxed);
        if let Ok(mut guard) = self.shared_state.lock() {
            *guard = next;
        }

        if should_run && self.worker.is_none() && !self.mock_mode {
            self.start_worker();
        } else if !should_run && self.worker.is_some() {
            stop_handle = self.detach_worker_for_stop();
        }
        stop_handle
    }

    pub fn update_state(&mut self, next: FlexikeyState, disable_left_win: bool) {
        if let Some(h) = self.update_state_detached(next, disable_left_win) {
            h.finish();
        }
    }

    pub fn ensure_running(&mut self, disable_left_win: bool) {
        let cur = self.snapshot();
        self.update_state(cur, disable_left_win);
    }

    pub fn snapshot(&self) -> FlexikeyState {
        let mut st = self.shared_state.lock().map(|g| g.clone()).unwrap_or_default();
        st.keyboard_hook_active = self.is_hook_active();
        st
    }

    pub fn clear_heatmap(&self) {
        if let Ok(mut g) = self.shared_state.lock() {
            g.heatmap.clear();
        }
    }

    pub fn simulate_keypress_for_test(&self, key: &str) {
        let up = key.to_uppercase();
        let mut launch_cmd: Option<String> = None;
        if let Ok(mut g) = self.shared_state.lock() {
            if g.heatmap_enabled {
                *g.heatmap.entry(up.clone()).or_insert(0) += 1;
            }
            if g.enabled {
                if let Some(prof) = g.profiles.get(g.active_profile_idx) {
                    for b in &prof.bindings {
                        if b.trigger_key.eq_ignore_ascii_case(&up)
                            || (key_name_to_code(&b.trigger_key).is_some()
                                && key_name_to_code(&b.trigger_key) == key_name_to_code(&up))
                        {
                            if let KeyAction::LaunchApp { ref command } = b.action {
                                if !command.trim().is_empty() {
                                    launch_cmd = Some(command.clone());
                                }
                            }
                            break;
                        }
                    }
                }
            }
        }
        if let (Some(cmd), Some(ref tx)) = (launch_cmd, &self.launch_tx) {
            let _ = tx.send(cmd);
        }
    }

    fn start_worker(&mut self) {
        let Some(dev_path) = find_internal_keyboard_evdev() else {
            warn!("Flexikey: could not find internal keyboard evdev device");
            return;
        };
        let Some(uinput_file) = create_virtual_uinput() else {
            warn!("Flexikey: failed to open /dev/uinput (requires root or uinput permission)");
            return;
        };
        let Some((wake_read_fd, wake_write_fd)) = create_wake_pipe() else {
            warn!("Flexikey: failed to create wakeup pipe");
            return;
        };

        // Fresh stop_flag per worker generation so detached stop handles never interfere with a new worker
        let stop = Arc::new(AtomicBool::new(false));
        self.stop_flag = stop.clone();
        self.wake_write_fd = Some(wake_write_fd);

        let state = self.shared_state.clone();
        let disable_win = self.disable_left_win.clone();
        let worker_active = self.worker_active.clone();
        let emergency_triggered = self.emergency_triggered.clone();
        let launch_tx = self.launch_tx.clone();
        let uinput = Arc::new(Mutex::new(uinput_file));

        info!("Starting Flexikey evdev->uinput engine (poll + async macro thread) on {dev_path}");
        self.worker = Some(thread::spawn(move || {
            let Ok(mut evdev) = OpenOptions::new().read(true).open(&dev_path) else {
                warn!("Flexikey failed to open {dev_path}");
                unsafe { libc::close(wake_read_fd); }
                return;
            };
            let fd = evdev.as_raw_fd();
            unsafe {
                let flags = libc::fcntl(fd, libc::F_GETFL);
                libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
                if libc::ioctl(fd, EVIOCGRAB, 1 as libc::c_int) < 0 {
                    warn!("Flexikey EVIOCGRAB failed; running passive heatmap-only mode");
                }
            }

            // Dedicated interruptible macro playback thread so long delays NEVER block evdev reading
            let (macro_tx, macro_rx) = std_mpsc::channel::<MacroJob>();
            let macro_uinput = uinput.clone();
            let macro_stop = stop.clone();
            let macro_thread = thread::spawn(move || {
                while let Ok(job) = macro_rx.recv() {
                    if macro_stop.load(Ordering::Relaxed) {
                        break;
                    }
                    match job {
                        MacroJob::Stop => break,
                        MacroJob::Text(text) => {
                            for ch in text.chars() {
                                if macro_stop.load(Ordering::Relaxed) {
                                    break;
                                }
                                let s = ch.to_uppercase().to_string();
                                if let Some(kc) = key_name_to_code(&s) {
                                    let need_shift = ch.is_ascii_uppercase();
                                    if need_shift {
                                        emit_event_shared(&macro_uinput, EV_KEY, 42, 1);
                                        emit_event_shared(&macro_uinput, EV_SYN, SYN_REPORT, 0);
                                    }
                                    emit_key_click_shared(&macro_uinput, kc);
                                    if need_shift {
                                        emit_event_shared(&macro_uinput, EV_KEY, 42, 0);
                                        emit_event_shared(&macro_uinput, EV_SYN, SYN_REPORT, 0);
                                    }
                                }
                            }
                        }
                        MacroJob::Recorded { steps, enable_delay } => {
                            for step in steps {
                                if enable_delay && step.delay_ms > 0 {
                                    if !interruptible_sleep(step.delay_ms.min(5000) as u64, &macro_stop) {
                                        break;
                                    }
                                }
                                if macro_stop.load(Ordering::Relaxed) {
                                    break;
                                }
                                if let Some(kc) = key_name_to_code(&step.key) {
                                    emit_event_shared(&macro_uinput, EV_KEY, kc, if step.is_press { 1 } else { 0 });
                                    emit_event_shared(&macro_uinput, EV_SYN, SYN_REPORT, 0);
                                }
                            }
                        }
                    }
                }
            });

            worker_active.store(true, Ordering::SeqCst);

            let mut held_ctrl = false;
            let mut held_alt = false;
            let mut held_shift = false;
            let ev_size = std::mem::size_of::<InputEvent>();
            let mut pending_buf = Vec::<u8>::with_capacity(ev_size * 8);
            let mut read_chunk = [0u8; 512];

            let mut pfds = [
                libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: wake_read_fd,
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];

            'outer: while !stop.load(Ordering::Relaxed) {
                pfds[0].revents = 0;
                pfds[1].revents = 0;
                let pr = unsafe { libc::poll(pfds.as_mut_ptr(), 2, 500) };
                if pr < 0 {
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    warn!("Flexikey poll error: {err}");
                    break;
                }
                if pr == 0 {
                    continue;
                }
                if (pfds[1].revents & libc::POLLIN) != 0 {
                    break;
                }
                if (pfds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
                    warn!("Flexikey evdev device disconnected");
                    break;
                }
                if (pfds[0].revents & libc::POLLIN) == 0 {
                    continue;
                }

                // Drain all available bytes safely without losing alignment on partial reads
                loop {
                    match evdev.read(&mut read_chunk) {
                        Ok(0) => break 'outer,
                        Ok(n) => pending_buf.extend_from_slice(&read_chunk[..n]),
                        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                        Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(e) => {
                            warn!("Flexikey evdev read error: {e}");
                            break 'outer;
                        }
                    }
                }

                let mut offset = 0usize;
                while offset + ev_size <= pending_buf.len() {
                    let ev: InputEvent = unsafe {
                        std::ptr::read_unaligned(pending_buf[offset..].as_ptr() as *const InputEvent)
                    };
                    offset += ev_size;

                    if ev.type_ != EV_KEY {
                        emit_event_shared(&uinput, ev.type_, ev.code, ev.value);
                        continue;
                    }

                    // Track modifiers for emergency kill chord (Ctrl+Alt+Shift+Backspace)
                    match ev.code {
                        29 | 97 => held_ctrl = ev.value != 0,
                        56 | 100 => held_alt = ev.value != 0,
                        42 | 54 => held_shift = ev.value != 0,
                        14 if ev.value == 1 && held_ctrl && held_alt && held_shift => {
                            warn!("Flexikey emergency unlock chord triggered!");
                            if let Ok(mut g) = state.lock() {
                                g.enabled = false;
                            }
                            emergency_triggered.store(true, Ordering::SeqCst);
                            break 'outer;
                        }
                        _ => {}
                    }

                    // Left Win key lock
                    if ev.code == 125 && disable_win.load(Ordering::Relaxed) {
                        continue;
                    }

                    let key_label = code_to_key_name(ev.code);
                    let mut matched_action: Option<KeyAction> = None;
                    if let Ok(mut g) = state.lock() {
                        if g.heatmap_enabled && ev.value == 1 {
                            *g.heatmap.entry(key_label.clone()).or_insert(0) += 1;
                        }
                        if g.enabled {
                            if let Some(prof) = g.profiles.get(g.active_profile_idx) {
                                for b in &prof.bindings {
                                    if key_name_to_code(&b.trigger_key) == Some(ev.code) {
                                        matched_action = Some(b.action.clone());
                                        break;
                                    }
                                }
                            }
                        }
                    }

                    match matched_action {
                        None => {
                            emit_event_shared(&uinput, ev.type_, ev.code, ev.value);
                            emit_event_shared(&uinput, EV_SYN, SYN_REPORT, 0);
                        }
                        Some(KeyAction::Disable) => {}
                        Some(KeyAction::RemapKey { target_key }) => {
                            if let Some(tc) = key_name_to_code(&target_key) {
                                emit_event_shared(&uinput, EV_KEY, tc, ev.value);
                                emit_event_shared(&uinput, EV_SYN, SYN_REPORT, 0);
                            }
                        }
                        Some(KeyAction::TextMacro { text }) if ev.value == 1 => {
                            let _ = macro_tx.send(MacroJob::Text(text));
                        }
                        Some(KeyAction::RecordedMacro { steps, enable_delay }) if ev.value == 1 => {
                            let _ = macro_tx.send(MacroJob::Recorded { steps, enable_delay });
                        }
                        Some(KeyAction::LaunchApp { command }) if ev.value == 1 => {
                            // B2 Security: NEVER spawn shell as root; emit D-Bus signal to user session!
                            let trimmed = command.trim();
                            if !trimmed.is_empty() {
                                if let Some(ref tx) = launch_tx {
                                    let _ = tx.send(trimmed.to_string());
                                } else {
                                    warn!("LaunchApp '{trimmed}' ignored: no session signal channel attached");
                                }
                            }
                        }
                        _ => {}
                    }
                }
                if offset > 0 {
                    pending_buf.drain(..offset);
                }
            }

            worker_active.store(false, Ordering::SeqCst);
            stop.store(true, Ordering::SeqCst);
            let _ = macro_tx.send(MacroJob::Stop);
            let _ = macro_thread.join();

            unsafe {
                libc::ioctl(fd, EVIOCGRAB, 0 as libc::c_int);
                if let Ok(u) = uinput.lock() {
                    libc::ioctl(u.as_raw_fd(), UI_DEV_DESTROY);
                }
                libc::close(wake_read_fd);
            }
            info!("Flexikey evdev->uinput worker stopped cleanly");
        }));
    }

    pub fn detach_worker_for_stop(&mut self) -> Option<FlexikeyStopHandle> {
        self.stop_flag.store(true, Ordering::SeqCst);
        let worker = self.worker.take()?;
        let wake_write_fd = self.wake_write_fd.take().unwrap_or(-1);
        Some(FlexikeyStopHandle {
            stop_flag: self.stop_flag.clone(),
            wake_write_fd,
            worker,
        })
    }

    pub fn stop_worker(&mut self) {
        if let Some(h) = self.detach_worker_for_stop() {
            h.finish();
        }
    }
}

impl Drop for FlexikeyEngine {
    fn drop(&mut self) {
        self.stop_worker();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cc_protocol::types::KeyBinding;

    #[test]
    fn launch_app_emits_channel_event_instead_of_root_shell() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut st = FlexikeyState::default();
        st.enabled = true;
        st.profiles[0].bindings.push(KeyBinding {
            trigger_key: "F1".into(),
            is_mouse: false,
            action: KeyAction::LaunchApp {
                command: "firefox".into(),
            },
        });
        let eng = FlexikeyEngine::new(st, true, Some(tx));
        eng.simulate_keypress_for_test("F1");
        assert_eq!(rx.try_recv().ok().as_deref(), Some("firefox"));
    }

    #[test]
    fn interruptible_sleep_exits_promptly_on_stop_flag() {
        let stop = Arc::new(AtomicBool::new(true));
        let start = std::time::Instant::now();
        assert!(!interruptible_sleep(5000, &stop));
        assert!(start.elapsed() < Duration::from_millis(100));
    }
}
