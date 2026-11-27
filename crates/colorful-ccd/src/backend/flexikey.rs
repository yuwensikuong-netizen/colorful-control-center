//! Module 7: Flexikey Macro, Key Remapping, Text Injection & Keystroke Heatmap Engine.
//! Uses Linux kernel `evdev` + `/dev/uinput` so it works identically on BOTH Wayland and X11!
//! Includes built-in emergency unlock chord (Ctrl+Alt+Shift+Backspace) to prevent lockout.

use cc_protocol::types::{FlexikeyProfile, FlexikeyState, KeyAction};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::io::AsRawFd;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::thread;
use std::time::Duration;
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
        "KEY_ENTER" | "ENTER" => 28, "KEY_LEFTCTRL" | "LCTRL" => 29,
        "KEY_A" | "A" => 30, "KEY_S" | "S" => 31, "KEY_D" | "D" => 32, "KEY_F" | "F" => 33,
        "KEY_G" | "G" => 34, "KEY_H" | "H" => 35, "KEY_J" | "J" => 36, "KEY_K" | "K" => 37,
        "KEY_L" | "L" => 38, "KEY_SEMICOLON" | ";" => 39, "KEY_APOSTROPHE" | "'" => 40, "KEY_GRAVE" | "`" => 41,
        "KEY_LEFTSHIFT" | "LSHIFT" => 42, "KEY_BACKSLASH" | "\\" => 43,
        "KEY_Z" | "Z" => 44, "KEY_X" | "X" => 45, "KEY_C" | "C" => 46, "KEY_V" | "V" => 47,
        "KEY_B" | "B" => 48, "KEY_N" | "N" => 49, "KEY_M" | "M" => 50, "KEY_COMMA" | "," => 51,
        "KEY_DOT" | "." => 52, "KEY_SLASH" | "/" => 53, "KEY_RIGHTSHIFT" | "RSHIFT" => 54,
        "KEY_LEFTALT" | "LALT" => 56, "KEY_SPACE" | "SPACE" | " " => 57, "KEY_CAPSLOCK" | "CAPS" => 58,
        "KEY_F1" | "F1" => 59, "KEY_F2" | "F2" => 60, "KEY_F3" | "F3" => 61, "KEY_F4" | "F4" => 62,
        "KEY_F5" | "F5" => 63, "KEY_F6" | "F6" => 64, "KEY_F7" | "F7" => 65, "KEY_F8" | "F8" => 66,
        "KEY_F9" | "F9" => 67, "KEY_F10" | "F10" => 68, "KEY_F11" | "F11" => 87, "KEY_F12" | "F12" => 88,
        "KEY_LEFTMETA" | "LWIN" | "SUPER" => 125,
        "KEY_UP" | "UP" => 103, "KEY_LEFT" | "LEFT" => 105, "KEY_RIGHT" | "RIGHT" => 106, "KEY_DOWN" | "DOWN" => 108,
        "BTN_LEFT" => 0x110, "BTN_RIGHT" => 0x111, "BTN_MIDDLE" => 0x112, "BTN_SIDE" => 0x113, "BTN_EXTRA" => 0x114,
        _ => return None,
    };
    Some(code)
}

pub fn code_to_key_name(code: u16) -> String {
    match code {
        1 => "ESC", 2 => "1", 3 => "2", 4 => "3", 5 => "4", 6 => "5", 7 => "6", 8 => "7", 9 => "8", 10 => "9", 11 => "0",
        14 => "BACKSPACE", 15 => "TAB",
        16 => "Q", 17 => "W", 18 => "E", 19 => "R", 20 => "T", 21 => "Y", 22 => "U", 23 => "I", 24 => "O", 25 => "P",
        28 => "ENTER", 29 => "LCTRL",
        30 => "A", 31 => "S", 32 => "D", 33 => "F", 34 => "G", 35 => "H", 36 => "J", 37 => "K", 38 => "L",
        42 => "LSHIFT", 44 => "Z", 45 => "X", 46 => "C", 47 => "V", 48 => "B", 49 => "N", 50 => "M",
        56 => "LALT", 57 => "SPACE", 58 => "CAPS",
        59 => "F1", 60 => "F2", 61 => "F3", 62 => "F4", 63 => "F5", 64 => "F6",
        65 => "F7", 66 => "F8", 67 => "F9", 68 => "F10", 87 => "F11", 88 => "F12",
        103 => "UP", 105 => "LEFT", 106 => "RIGHT", 108 => "DOWN", 125 => "LWIN",
        _ => return format!("KEY_{code}"),
    }
    .to_string()
}

fn emit_event(uinput: &mut File, type_: u16, code: u16, value: i32) {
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
    let _ = uinput.write_all(bytes);
}

fn emit_key_click(uinput: &mut File, code: u16) {
    emit_event(uinput, EV_KEY, code, 1);
    emit_event(uinput, EV_SYN, SYN_REPORT, 0);
    emit_event(uinput, EV_KEY, code, 0);
    emit_event(uinput, EV_SYN, SYN_REPORT, 0);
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
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with("event") {
            continue;
        }
        let dev_name = fs::read_to_string(entry.path().join("device/name"))
            .unwrap_or_default()
            .to_lowercase();
        if (dev_name.contains("at translated set 2 keyboard") || dev_name.contains("keyboard"))
            && !dev_name.contains("flexikey")
            && !dev_name.contains("hotkey")
        {
            return Some(format!("/dev/input/{name}"));
        }
    }
    None
}

pub struct FlexikeyEngine {
    stop_flag: Arc<AtomicBool>,
    pub shared_state: Arc<Mutex<FlexikeyState>>,
    pub disable_left_win: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
    mock_mode: bool,
}

impl FlexikeyEngine {
    pub fn new(initial: FlexikeyState, mock_mode: bool) -> Self {
        Self {
            stop_flag: Arc::new(AtomicBool::new(false)),
            shared_state: Arc::new(Mutex::new(initial)),
            disable_left_win: Arc::new(AtomicBool::new(false)),
            worker: None,
            mock_mode,
        }
    }

    pub fn update_state(&mut self, mut next: FlexikeyState, disable_left_win: bool) {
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

        let should_run = next.enabled || disable_left_win;
        self.disable_left_win.store(disable_left_win, Ordering::Relaxed);
        if let Ok(mut guard) = self.shared_state.lock() {
            *guard = next;
        }

        if should_run && self.worker.is_none() && !self.mock_mode {
            self.start_worker();
        } else if !should_run && self.worker.is_some() {
            self.stop_worker();
        }
    }

    pub fn snapshot(&self) -> FlexikeyState {
        self.shared_state.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn clear_heatmap(&self) {
        if let Ok(mut g) = self.shared_state.lock() {
            g.heatmap.clear();
        }
    }

    pub fn simulate_keypress_for_test(&self, key: &str) {
        if let Ok(mut g) = self.shared_state.lock() {
            if g.heatmap_enabled {
                *g.heatmap.entry(key.to_uppercase()).or_insert(0) += 1;
            }
        }
    }

    fn start_worker(&mut self) {
        let Some(dev_path) = find_internal_keyboard_evdev() else {
            warn!("Flexikey: could not find internal keyboard evdev device");
            return;
        };
        let Some(mut uinput) = create_virtual_uinput() else {
            warn!("Flexikey: failed to open /dev/uinput (requires root or uinput permission)");
            return;
        };

        self.stop_flag.store(false, Ordering::SeqCst);
        let stop = self.stop_flag.clone();
        let state = self.shared_state.clone();
        let disable_win = self.disable_left_win.clone();

        info!("Starting Flexikey evdev->uinput engine on {dev_path}");
        self.worker = Some(thread::spawn(move || {
            let Ok(mut evdev) = OpenOptions::new().read(true).open(&dev_path) else {
                warn!("Flexikey failed to open {dev_path}");
                return;
            };
            let fd = evdev.as_raw_fd();
            // Non-blocking read so we can exit promptly on stop_flag
            unsafe {
                let flags = libc::fcntl(fd, libc::F_GETFL);
                libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
                if libc::ioctl(fd, EVIOCGRAB, 1 as libc::c_int) < 0 {
                    warn!("Flexikey EVIOCGRAB failed; running passive heatmap-only mode");
                }
            }

            let mut held_ctrl = false;
            let mut held_alt = false;
            let mut held_shift = false;
            let mut raw = [0u8; std::mem::size_of::<InputEvent>()];

            while !stop.load(Ordering::Relaxed) {
                match evdev.read_exact(&mut raw) {
                    Ok(()) => {
                        let ev: InputEvent = unsafe { std::ptr::read_unaligned(raw.as_ptr() as *const _) };
                        if ev.type_ != EV_KEY {
                            emit_event(&mut uinput, ev.type_, ev.code, ev.value);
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
                                break;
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
                                emit_event(&mut uinput, ev.type_, ev.code, ev.value);
                                emit_event(&mut uinput, EV_SYN, SYN_REPORT, 0);
                            }
                            Some(KeyAction::Disable) => {}
                            Some(KeyAction::RemapKey { target_key }) => {
                                if let Some(tc) = key_name_to_code(&target_key) {
                                    emit_event(&mut uinput, EV_KEY, tc, ev.value);
                                    emit_event(&mut uinput, EV_SYN, SYN_REPORT, 0);
                                }
                            }
                            Some(KeyAction::TextMacro { text }) if ev.value == 1 => {
                                for ch in text.chars() {
                                    let s = ch.to_uppercase().to_string();
                                    if let Some(kc) = key_name_to_code(&s) {
                                        let need_shift = ch.is_ascii_uppercase();
                                        if need_shift {
                                            emit_event(&mut uinput, EV_KEY, 42, 1);
                                            emit_event(&mut uinput, EV_SYN, SYN_REPORT, 0);
                                        }
                                        emit_key_click(&mut uinput, kc);
                                        if need_shift {
                                            emit_event(&mut uinput, EV_KEY, 42, 0);
                                            emit_event(&mut uinput, EV_SYN, SYN_REPORT, 0);
                                        }
                                    }
                                }
                            }
                            Some(KeyAction::RecordedMacro { steps, enable_delay }) if ev.value == 1 => {
                                for step in steps {
                                    if enable_delay && step.delay_ms > 0 {
                                        thread::sleep(Duration::from_millis(step.delay_ms.min(5000) as u64));
                                    }
                                    if let Some(kc) = key_name_to_code(&step.key) {
                                        emit_event(&mut uinput, EV_KEY, kc, if step.is_press { 1 } else { 0 });
                                        emit_event(&mut uinput, EV_SYN, SYN_REPORT, 0);
                                    }
                                }
                            }
                            Some(KeyAction::LaunchApp { command }) if ev.value == 1 => {
                                let _ = std::process::Command::new("sh").args(["-c", &command]).spawn();
                            }
                            _ => {}
                        }
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(4));
                    }
                    Err(_) => break,
                }
            }

            unsafe {
                libc::ioctl(fd, EVIOCGRAB, 0 as libc::c_int);
                libc::ioctl(uinput.as_raw_fd(), UI_DEV_DESTROY);
            }
            info!("Flexikey evdev->uinput worker stopped cleanly");
        }));
    }

    pub fn stop_worker(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

impl Drop for FlexikeyEngine {
    fn drop(&mut self) {
        self.stop_worker();
    }
}
