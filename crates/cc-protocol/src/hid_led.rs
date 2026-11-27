//! Exact USB HID Feature Report builders for:
//! - ITE 8910 Per-Key RGB Keyboard (`VID 0x048D, PID 0x8910`, 16-byte Feature Report, Report ID `0xCC`)
//! - ITE 8297 Lightbar / LOGO (`VID 0x048D, PID 0x8297`, 64-byte Feature Report, Report ID `0xCC`)
//! Verified against disassembly of `perkey_api.dll` and `LineLEDAPI.dll`.

use crate::types::{LedEffect, RgbColor};

pub const ITE_VENDOR_ID: u16 = 0x048D;
pub const ITE_PERKEY_PID: u16 = 0x8910;
pub const ITE_LIGHTBAR_PID: u16 = 0x8297;
pub const HID_REPORT_ID_CC: u8 = 0xCC;

/* ============================================================================
 * ITE 8910 Per-Key Keyboard (16-byte HID Feature Reports)
 * ============================================================================ */

pub fn ite8910_packet(b0: u8, b1: u8, b2: u8, b3: u8, b4: u8) -> [u8; 16] {
    let mut pkt = [0u8; 16];
    pkt[0] = HID_REPORT_ID_CC;
    pkt[1] = b0;
    pkt[2] = b1;
    pkt[3] = b2;
    pkt[4] = b3;
    pkt[5] = b4;
    pkt
}

pub fn ite8910_set_power_brightness(enabled: bool, brightness_0_to_4: u8, speed: u8) -> [u8; 16] {
    if !enabled || brightness_0_to_4 == 0 {
        ite8910_packet(9, 0, 0, 0, 0)
    } else {
        ite8910_packet(9, brightness_0_to_4.min(4), speed.clamp(1, 10), 0, 0)
    }
}

pub fn ite8910_clear_all() -> [u8; 16] {
    ite8910_packet(0, 12, 0, 0, 0)
}

pub fn ite8910_init_static_mode() -> [u8; 16] {
    ite8910_packet(0, 4, 0, 0, 0)
}

pub fn ite8910_set_key_color(key_index: u8, color: RgbColor) -> [u8; 16] {
    ite8910_packet(1, key_index, color.r, color.g, color.b)
}

pub fn ite8910_set_boot_override(enable: bool) -> [u8; 16] {
    ite8910_packet(32, if enable { 1 } else { 0 }, 0, 0, 0)
}

/// Built-in ITE 8910 hardware effects matching `LedKeyboardSetting.cs` L2633-2700
pub fn ite8910_set_effect(effect: LedEffect, color: RgbColor, custom_color: bool, speed: u8) -> [u8; 16] {
    match effect {
        LedEffect::Ripple => {
            if custom_color {
                ite8910_packet(7, speed.clamp(1, 10), color.r, color.g, color.b)
            } else {
                ite8910_packet(7, 0xFF, speed.clamp(1, 10), 0, 0)
            }
        }
        LedEffect::Reactive => {
            if custom_color {
                ite8910_packet(8, speed.clamp(1, 10), color.r, color.g, color.b)
            } else {
                ite8910_packet(8, 0xFF, speed.clamp(1, 10), 0, 0)
            }
        }
        LedEffect::Wave => ite8910_packet(21, if custom_color { 161 } else { 113 }, color.r, color.g, color.b),
        LedEffect::Breath => ite8910_packet(21, if custom_color { 162 } else { 114 }, color.r, color.g, color.b),
        LedEffect::Scan => ite8910_packet(21, if custom_color { 163 } else { 115 }, color.r, color.g, color.b),
        LedEffect::Blink => ite8910_packet(21, if custom_color { 164 } else { 116 }, color.r, color.g, color.b),
        LedEffect::Random => ite8910_packet(21, if custom_color { 165 } else { 117 }, color.r, color.g, color.b),
        LedEffect::Snake => ite8910_packet(21, if custom_color { 166 } else { 118 }, color.r, color.g, color.b),
        LedEffect::Cycle => ite8910_packet(21, 119, 0, 0, 0),
        _ => ite8910_init_static_mode(),
    }
}

/* ============================================================================
 * ITE 8297 Lightbar / LOGO (64-byte HID Feature Reports)
 * ============================================================================ */

pub const LIGHTBAR_CMD_STATIC: u8 = 176; // 0xB0
pub const LIGHTBAR_CMD_BREATH: u8 = 178; // 0xB2
pub const LIGHTBAR_CMD_BLINK: u8 = 179;  // 0xB3
pub const LIGHTBAR_CMD_METEOR: u8 = 181; // 0xB5
pub const LIGHTBAR_CMD_BRIGHTNESS: u8 = 191; // 0xBF

pub fn ite8297_packet(cmd: u8, payload: &[u8]) -> [u8; 64] {
    let mut pkt = [0u8; 64];
    pkt[0] = HID_REPORT_ID_CC;
    pkt[1] = cmd;
    let n = payload.len().min(62);
    pkt[2..2 + n].copy_from_slice(&payload[..n]);
    pkt
}

pub fn ite8297_set_off() -> [u8; 64] {
    ite8297_packet(LIGHTBAR_CMD_BRIGHTNESS, &[0])
}

pub fn ite8297_set_brightness(level_0_to_4: u8) -> [u8; 64] {
    ite8297_packet(LIGHTBAR_CMD_BRIGHTNESS, &[level_0_to_4.min(4)])
}

pub fn ite8297_set_effect(effect: LedEffect, speed: u8, color: RgbColor, submode: u8) -> [u8; 64] {
    let cmd = match effect {
        LedEffect::Breath => LIGHTBAR_CMD_BREATH,
        LedEffect::Blink | LedEffect::Flash => LIGHTBAR_CMD_BLINK,
        LedEffect::Meteor | LedEffect::Wave => LIGHTBAR_CMD_METEOR,
        _ => LIGHTBAR_CMD_STATIC,
    };
    ite8297_packet(cmd, &[submode, speed.clamp(1, 10), color.r, color.g, color.b])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ite8910_static_key() {
        let pkt = ite8910_set_key_color(42, RgbColor::new(10, 20, 30));
        assert_eq!(&pkt[..6], &[0xCC, 1, 42, 10, 20, 30]);
        assert_eq!(pkt.len(), 16);
    }

    #[test]
    fn test_ite8297_lightbar_static() {
        let pkt = ite8297_set_effect(LedEffect::Static, 5, RgbColor::new(0, 168, 255), 0);
        assert_eq!(&pkt[..7], &[0xCC, 176, 0, 5, 0, 168, 255]);
        assert_eq!(pkt.len(), 64);
    }
}
