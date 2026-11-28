//! Exact byte-level encoders & decoders for Colorful / Clevo DCHU (ACPI _DSM / WMI) commands.
//! Every command ID, subcommand byte, channel order, and slope formula is verified directly
//! against the original Control Center 3.0 v3.77 binaries.

use crate::types::*;

pub const CMD_GET_EVENT: u32 = 1;
pub const CMD_EXTENDED_PKG: u32 = 4;
pub const CMD_GET_WEBCAM_SW: u32 = 0x06;
pub const CMD_BATTERY_PKG: u32 = 7;
pub const CMD_GET_TOUCHPAD_SW: u32 = 0x09;
pub const CMD_TELEMETRY_PKG: u32 = 12;
pub const CMD_FAN_TABLE_READ: u32 = 13;
pub const CMD_FAN_TABLE_WRITE: u32 = 14;
pub const CMD_FEATURE_UWP_FLAGS: u32 = 16;
pub const CMD_OEM_INFO_PKG: u32 = 17;
pub const CMD_EXT_PLATFORM_PKG: u32 = 18;
pub const CMD_AIRPLANE_HOTKEY: u32 = 19;
pub const CMD_SET_FLIGHTMODE_SW: u32 = 0x20;
pub const CMD_SET_WEBCAM_SW: u32 = 0x22;
pub const CMD_SET_TOUCHPAD_SW: u32 = 0x2A;
pub const CMD_FEATURE_FLAGS_60: u32 = 60;
pub const CMD_INIT_WMI: u32 = 70;
pub const CMD_ENERGY_STAR_MODE: u32 = 79;
pub const CMD_FEATURE_FLAGS_82: u32 = 82;
pub const CMD_FEATURE_FLAGS_96: u32 = 96;
pub const CMD_KB_LED: u32 = 103;
pub const CMD_ENERGY_SAVE: u32 = 118;
pub const CMD_READ_FLEXICHARGER: u32 = 0x77;
pub const CMD_SYSTEM_CTRL: u32 = 121;
pub const CMD_FEATURE_FLAGS_122: u32 = 122;

/// Pack a subcommand into a 4-byte DCHU integer payload: `[val0, val1, val2, subcmd]`.
/// Matches Clevo `SetWMI(cmd, subcmd, data)` where `bytes[3] = subcmd`.
pub fn pack_subcmd(subcmd: u8, data: u32) -> [u8; 4] {
    let mut b = data.to_le_bytes();
    b[3] = subcmd;
    b
}

pub fn pack_subcmd_u32(subcmd: u8, data: u32) -> u32 {
    u32::from_le_bytes(pack_subcmd(subcmd, data))
}

/* ============================================================================
 * Power Mode & GPU MUX Encoders
 * ============================================================================ */

/// CMD 121, subcmd 25: Set situational power mode (0=Quiet, 1=PowerSaving, 2=Perf, 3=Entertainment)
pub fn encode_power_mode(mode: PowerMode, enable_dtt_bit: bool) -> (u32, u32) {
    let mut val = mode.as_u8() as u32;
    if mode == PowerMode::Performance && enable_dtt_bit {
        val |= 0x40;
    }
    (CMD_SYSTEM_CTRL, pack_subcmd_u32(25, val))
}

/// CMD 79 (`0x4F`): Energy Star / ADJP power profile (`dchu.asl:2656-2685`).
/// - 0: Performance / Entertainment (clear PSF1[5:4])
/// - 1: PowerSaving (PSF1[5:4] = 0x10)
/// - 2: Quiet (PSF1[5:4] = 0x20)
pub fn encode_energy_star_mode(mode: PowerMode) -> (u32, u32) {
    let val = match mode {
        PowerMode::Performance | PowerMode::Entertainment => 0,
        PowerMode::PowerSaving => 1,
        PowerMode::Quiet => 2,
    };
    (CMD_ENERGY_STAR_MODE, val)
}

/// Query current GPU MUX mode & supported modes mask: CMD 4 (`PK04`) package `[0x15, 0...]`.
pub fn encode_gpu_mux_query_block4() -> [u8; 256] {
    let mut buf = [0u8; 256];
    buf[0] = 0x15;
    buf
}

/// Parse CMD 4 (`PK04`) `0x15` response (`dchu.asl:489-510`):
/// - `buf[0]`: current mode (1=Integrated, 2=Discrete, 3=MsHybrid, 4=Dds)
/// - `buf[1] & 0x0F`: supported modes bitmask (bit0=Integrated, bit1=Discrete, bit2=MsHybrid, bit3=Dds)
pub fn parse_gpu_mux_query_block4(buf: &[u8]) -> Option<(GpuMuxMode, Vec<GpuMuxMode>)> {
    if buf.len() < 2 {
        return None;
    }
    let current = GpuMuxMode::from_bios_code(buf[0])?;
    let mask = buf[1] & 0x0F;
    let mut supported = Vec::with_capacity(4);
    if mask != 0 {
        const ORDERED_MODES: [(u8, GpuMuxMode); 4] = [
            (0x01, GpuMuxMode::Integrated),
            (0x02, GpuMuxMode::Discrete),
            (0x04, GpuMuxMode::MsHybrid),
            (0x08, GpuMuxMode::Dds),
        ];
        for (bit, mode) in ORDERED_MODES {
            if (mask & bit) != 0 {
                supported.push(mode);
            }
        }
        if !supported.contains(&current) {
            supported.push(current);
        }
    } else {
        supported.push(current);
    }
    Some((current, supported))
}

/// Modern GPU switch (`GPUSwitch_new`): CMD 4 (`PK04`) package `[0x16, bios_code (1..=4), 0...]`.
pub fn encode_gpu_mux_block4(mode: GpuMuxMode) -> [u8; 256] {
    let mut buf = [0u8; 256];
    buf[0] = 0x16;
    buf[1] = mode.to_bios_code();
    buf
}

/* ============================================================================
 * Fan Mode, Telemetry (Block 12), Curve Table (Block 13 & 14), Anti-Dust
 * ============================================================================ */

pub fn raw_tach_to_rpm(raw: u16) -> u32 {
    if raw == 0 || raw == 0xFFFF || raw < 200 {
        return 0;
    }
    2_156_220 / (raw as u32)
}

#[derive(Debug, Clone, Default)]
pub struct Block12Telemetry {
    pub cpu_rpm: u32,
    pub cpu_duty_pct: u8,
    pub cpu_temp_c: u8,
    pub gpu1_rpm: u32,
    pub gpu1_duty_pct: u8,
    pub gpu1_temp_c: u8,
    pub gpu2_rpm: u32,
    pub gpu2_duty_pct: u8,
    pub gpu2_temp_c: u8,
}

pub fn parse_block12_telemetry(buf: &[u8]) -> Option<Block12Telemetry> {
    if buf.len() < 25 {
        return None;
    }
    let cpu_raw = u16::from_be_bytes([buf[2], buf[3]]);
    let gpu1_raw = u16::from_be_bytes([buf[4], buf[5]]);
    let gpu2_raw = u16::from_be_bytes([buf[6], buf[7]]);
    Some(Block12Telemetry {
        cpu_rpm: raw_tach_to_rpm(cpu_raw),
        cpu_duty_pct: ((buf[16] as f64 / 255.0) * 100.0).round() as u8,
        cpu_temp_c: buf[18],
        gpu1_rpm: raw_tach_to_rpm(gpu1_raw),
        gpu1_duty_pct: ((buf[19] as f64 / 255.0) * 100.0).round() as u8,
        gpu1_temp_c: buf[21],
        gpu2_rpm: raw_tach_to_rpm(gpu2_raw),
        gpu2_duty_pct: ((buf[22] as f64 / 255.0) * 100.0).round() as u8,
        gpu2_temp_c: buf[24],
    })
}

#[derive(Debug, Clone)]
pub struct Block13Info {
    pub fan_count: u8,
    pub init_fan_mode: u8,
    pub kb_type_raw: u8,
    pub support_custom_fan: bool,
    pub support_maxq: bool,
    pub curves: FanCurveSet,
}

pub fn parse_block13_fan_table(buf: &[u8]) -> Option<Block13Info> {
    if buf.len() < 44 {
        return None;
    }
    let fan_count = buf[12];
    let init_fan_mode = buf[14];
    let kb_type_raw = buf[15];
    let flags43 = buf[43];
    let support_custom_fan = fan_count > 1 && ((flags43 >> 1) & 1) == 0;
    let support_maxq = init_fan_mode == 5;

    let parse_curve = |base: usize| -> FanCurve4 {
        let mut c = FanCurve4 {
            t1: buf[base],
            d1: ((buf[base + 1] as f64 / 255.0) * 100.0).round() as u8,
            t2: buf[base + 2],
            d2: ((buf[base + 3] as f64 / 255.0) * 100.0).round() as u8,
            t3: buf[base + 4],
            d3: ((buf[base + 5] as f64 / 255.0) * 100.0).round() as u8,
            t4: 100,
            d4: 100,
        };
        c.normalize();
        c
    };

    Some(Block13Info {
        fan_count,
        init_fan_mode,
        kb_type_raw,
        support_custom_fan,
        support_maxq,
        curves: FanCurveSet {
            cpu: parse_curve(16),
            gpu1: parse_curve(24),
            gpu2: parse_curve(32),
        },
    })
}

/// Exact slope calculation matching `FnKey.cs::Load_Rxx()`
pub fn calc_fan_slope(d_low: u8, d_high: u8, t_low: u8, t_high: u8) -> u16 {
    if t_high <= t_low || d_high <= d_low {
        return 0;
    }
    let slope = ((d_high - d_low) as f64 / (t_high - t_low) as f64) * 2.55 * 16.0;
    slope.round().clamp(0.0, 65535.0) as u16
}

/// Encode 256-byte Block 14 payload matching `FnKey.cs::SetCustomFanTable()`
pub fn encode_block14_fan_table(curves: &FanCurveSet) -> [u8; 256] {
    let mut cpu = curves.cpu;
    let mut gpu1 = curves.gpu1;
    let mut gpu2 = curves.gpu2;
    cpu.normalize();
    gpu1.normalize();
    gpu2.normalize();

    let pct_to_u8 = |p: u8| -> u8 { ((p as f64 / 100.0) * 255.0).round().clamp(0.0, 255.0) as u8 };

    let mut buf = [0u8; 256];
    buf[2] = cpu.t2;
    buf[3] = pct_to_u8(cpu.d2);
    buf[4] = cpu.t3;
    buf[5] = pct_to_u8(cpu.d3);

    buf[6] = gpu1.t2;
    buf[7] = pct_to_u8(gpu1.d2);
    buf[8] = gpu1.t3;
    buf[9] = pct_to_u8(gpu1.d3);

    buf[10] = gpu2.t2;
    buf[11] = pct_to_u8(gpu2.d2);
    buf[12] = gpu2.t3;
    buf[13] = pct_to_u8(gpu2.d3);

    let slopes = [
        calc_fan_slope(cpu.d1, cpu.d2, cpu.t1, cpu.t2),
        calc_fan_slope(cpu.d2, cpu.d3, cpu.t2, cpu.t3),
        calc_fan_slope(cpu.d3, cpu.d4, cpu.t3, cpu.t4),
        calc_fan_slope(gpu1.d1, gpu1.d2, gpu1.t1, gpu1.t2),
        calc_fan_slope(gpu1.d2, gpu1.d3, gpu1.t2, gpu1.t3),
        calc_fan_slope(gpu1.d3, gpu1.d4, gpu1.t3, gpu1.t4),
        calc_fan_slope(gpu2.d1, gpu2.d2, gpu2.t1, gpu2.t2),
        calc_fan_slope(gpu2.d2, gpu2.d3, gpu2.t2, gpu2.t3),
        calc_fan_slope(gpu2.d3, gpu2.d4, gpu2.t3, gpu2.t4),
    ];

    for (idx, slope) in slopes.iter().enumerate() {
        let pos = 14 + idx * 2;
        buf[pos] = (*slope >> 8) as u8;
        buf[pos + 1] = (*slope & 0xFF) as u8;
    }
    buf
}

pub fn encode_fan_mode(mode: FanMode) -> (u32, u32) {
    (CMD_SYSTEM_CTRL, pack_subcmd_u32(1, mode as u32))
}

pub fn encode_fan_offset(offset_pct: u8) -> (u32, u32) {
    let raw = ((offset_pct.min(100) as f64 / 100.0) * 255.0).round() as u32;
    (CMD_SYSTEM_CTRL, pack_subcmd_u32(14, raw))
}

pub fn encode_antidust_run_now() -> (u32, u32) {
    (CMD_SYSTEM_CTRL, pack_subcmd_u32(41, 1))
}

pub fn encode_antidust_schedule(cfg: &AntiDustConfig) -> (u32, u32) {
    let resume_bit = if cfg.run_on_resume { 1u32 } else { 0u32 };
    let val = (cfg.day_mask as u32 & 0x7F) | (resume_bit << 7) | ((cfg.hour.min(23) as u32) << 8);
    (CMD_SYSTEM_CTRL, pack_subcmd_u32(40, val))
}

pub fn encode_antidust_status_query() -> [u8; 256] {
    let mut buf = [0u8; 256];
    buf[0] = 1;
    buf[1] = 163;
    buf[6] = 184;
    buf
}

/* ============================================================================
 * Battery (Block 7), FlexiCharger, Refresh & EnergySave (CMD 118)
 * ============================================================================ */

#[derive(Debug, Clone, Default)]
pub struct Block7Battery {
    pub version: u16,
    pub manufacture_date: u16,
    pub cycle_count: u16,
    pub full_charge_capacity: u16,
    pub design_capacity: u16,
    pub battery_status: u16,
    pub pf_status: u32,
    pub operation_status: u32,
    pub stop_charging_threshold: u8,
}

/// Decode Smart Battery Specification (SBS) 16-bit ManufactureDate into `YYYY-MM-DD`.
/// Bit layout: bits[15:9] = year - 1980, bits[8:5] = month (1..=12), bits[4:0] = day (1..=31).
pub fn format_sbs_date(raw: u16) -> Option<String> {
    let year = ((raw >> 9) as u32) + 1980;
    let month = ((raw >> 5) & 0x0F) as u32;
    let day = (raw & 0x1F) as u32;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    Some(format!("{:04}-{:02}-{:02}", year, month, day))
}

impl Block7Battery {
    pub fn manufacture_date_str(&self) -> Option<String> {
        format_sbs_date(self.manufacture_date)
    }
}

pub fn parse_block7_battery(buf: &[u8]) -> Option<Block7Battery> {
    if buf.len() < 21 {
        return None;
    }
    Some(Block7Battery {
        version: u16::from_le_bytes([buf[0], buf[1]]),
        manufacture_date: u16::from_le_bytes([buf[2], buf[3]]),
        cycle_count: u16::from_le_bytes([buf[4], buf[5]]),
        full_charge_capacity: u16::from_le_bytes([buf[6], buf[7]]),
        design_capacity: u16::from_le_bytes([buf[8], buf[9]]),
        battery_status: u16::from_le_bytes([buf[10], buf[11]]),
        pf_status: u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]),
        operation_status: u32::from_le_bytes([buf[16], buf[17], buf[18], buf[19]]),
        stop_charging_threshold: buf[20],
    })
}

/// Energy Save schedule CMD 118 (`0x76`) 4-step sequence (`dchu.asl:3068-3144`).
/// Emits only subcommands `0x01..=0x04` (RTC + day masks + Schedule 1/2);
/// intentionally never emits `0x05`/`0x06`, which belong to FlexiCharger (`FCMD 0xCB`).
pub fn encode_energy_save_sequence(
    profile: &EnergySaveProfile,
    dow_sun0: u8,
    hour: u8,
    min: u8,
    sec: u8,
    enable: bool,
) -> Vec<(u32, u32)> {
    let mut cmds = Vec::with_capacity(4);

    // 1. Sync RTC time (0x01)
    let rtc = 0x0100_0000u32
        | (sec as u32 & 0x3F)
        | ((min as u32 & 0x3F) << 6)
        | ((hour as u32 & 0x1F) << 12)
        | ((dow_sun0 as u32 & 0x07) << 17);
    cmds.push((CMD_ENERGY_SAVE, rtc));

    // 2. Schedule 1 & Schedule 2 day masks (0x02 -> C701 = byte0, C801 = byte1)
    let day_byte = if profile.everyday { 0xFF } else { profile.days_mask & 0x7F };
    let s1_days = if enable && profile.schedule1_enabled { day_byte } else { 0 };
    let s2_days = if enable && profile.schedule2_enabled { day_byte } else { 0 };
    let days_cmd = 0x0200_0000u32 | (s1_days as u32) | ((s2_days as u32) << 8);
    cmds.push((CMD_ENERGY_SAVE, days_cmd));

    // 3. Schedule 1 hours (0x03 -> FCMD 0xC7)
    let s1 = if enable && profile.schedule1_enabled {
        0x0300_0000u32
            | ((profile.schedule1_start_hour as u32 & 0x1F) << 6)
            | ((profile.schedule1_end_hour as u32 & 0x1F) << 17)
    } else {
        0x0300_0000u32
    };
    cmds.push((CMD_ENERGY_SAVE, s1));

    // 4. Schedule 2 hours (0x04 -> FCMD 0xC8)
    let s2 = if enable && profile.schedule2_enabled {
        0x0400_0000u32
            | ((profile.schedule2_start_hour as u32 & 0x1F) << 6)
            | ((profile.schedule2_end_hour as u32 & 0x1F) << 17)
    } else {
        0x0400_0000u32
    };
    cmds.push((CMD_ENERGY_SAVE, s2));

    cmds
}

pub fn encode_battery_ac_off(ac_off: bool) -> (u32, u32) {
    (CMD_SYSTEM_CTRL, pack_subcmd_u32(28, if ac_off { 1 } else { 0 }))
}

pub fn encode_battery_refresh_flag(active: bool) -> (u32, u32) {
    (CMD_SYSTEM_CTRL, pack_subcmd_u32(29, if active { 1 } else { 0 }))
}

pub fn encode_battery_flexi_discharge(active: bool) -> (u32, u32) {
    (CMD_ENERGY_SAVE, pack_subcmd_u32(7, if active { 1 } else { 0 }))
}

/* ============================================================================
 * WMI Single-Zone / 3-Zone Keyboard LED Encoders (CMD 103 / 0x67)
 * ============================================================================ */

pub const KBD_ZONE_LEFT: u8 = 0xF0;
pub const KBD_ZONE_MID: u8 = 0xF1;
pub const KBD_ZONE_RIGHT: u8 = 0xF2;
pub const KBD_ZONE_LIGHTBAR: u8 = 0xF3;
pub const KBD_ZONE_LOGO: u8 = 0xF6;

pub fn encode_wmi_kbd_brightness(level_0_to_4: u8) -> (u32, u32) {
    let raw = match level_0_to_4 {
        0 => 0u32,
        1 => 47,
        2 => 95,
        3 => 143,
        _ => 191,
    };
    (CMD_KB_LED, 0xF400_0000u32 | raw)
}

pub fn encode_wmi_kbd_power(
    enabled: bool,
    left: bool,
    mid: bool,
    right: bool,
    logo: bool,
    lightbar: bool,
) -> (u32, u32) {
    let val = if enabled {
        0xE000_0007u32
            | (1 << 12)
            | ((logo as u32) << 13)
            | (1 << 14)
            | ((lightbar as u32) << 15)
            | ((left as u32) << 16)
            | ((mid as u32) << 17)
            | ((right as u32) << 18)
    } else {
        0xE000_0000u32
    };
    (CMD_KB_LED, val)
}

/// Exact BRG channel ordering verified in `FnKey.cs::SetColor()`:
/// `(zone << 24) | (B << 16) | (R << 8) | G`
pub fn encode_wmi_kbd_zone_color(zone: u8, color: RgbColor, scale_blue_200: bool) -> (u32, u32) {
    let b = if scale_blue_200 {
        ((color.b as f64) * (200.0 / 255.0)).round() as u32
    } else {
        color.b as u32
    };
    let val = ((zone as u32) << 24) | (b << 16) | ((color.r as u32) << 8) | (color.g as u32);
    (CMD_KB_LED, val)
}

pub fn encode_wmi_kbd_effect(effect: LedEffect) -> Option<(u32, u32)> {
    let v = match effect {
        LedEffect::Breath => 0x1002_A000,
        LedEffect::Cycle => 0x3301_0000,
        LedEffect::Random => 0x7000_0000,
        LedEffect::Dance => 0x8000_0000,
        LedEffect::Tempo => 0x9000_0000,
        LedEffect::Flash => 0xA000_0000,
        LedEffect::Wave => 0xB000_0000,
        _ => return None,
    };
    Some((CMD_KB_LED, v))
}

pub fn encode_wmi_kbd_static_mode() -> (u32, u32) {
    (CMD_KB_LED, 0x0000_0007)
}

pub fn encode_wmi_kbd_speed(speed_1_to_10: u8) -> (u32, u32) {
    let nibble = (speed_1_to_10.clamp(1, 10) - 1) as u32;
    (CMD_KB_LED, 0xD000_0000 | (nibble << 12))
}

pub fn encode_kbd_sleep_timer(enabled: bool, seconds: u16) -> (u32, u32) {
    let val = if enabled {
        0x1800_00FFu32 | ((seconds as u32) << 8)
    } else {
        0x1800_0000u32
    };
    (CMD_SYSTEM_CTRL, val)
}

pub fn encode_kbd_boot_effect(override_enable: bool) -> (u32, u32) {
    (CMD_SYSTEM_CTRL, 0x1E00_0000u32 | (override_enable as u32))
}

/* ============================================================================
 * Fn WMI Event Decoder (ABBC0F6B -> GetEvent)
 * ============================================================================ */

pub fn decode_fn_event(raw_code: u32, timestamp_ms: u64) -> OsdEvent {
    let event_id = (raw_code & 0xFF) as u8;
    let event_data = ((raw_code >> 8) & 0xFF) as u8;

    let (icon, title, subtitle, value_pct) = match event_id {
        37 => ("keyboard", "Fn 锁定", "状态已切换", None),
        57 | 131 => ("keyboard", "键盘灯色切换", "RGB Color Cycle", None),
        58 => ("fan", "风扇模式", "Turbo 狂暴", Some(100)),
        64 => ("fan", "防尘风扇", "正在高速反转清灰...", None),
        72 => ("keyboard", "Fn 锁定", "已关闭 (Fn Lock Off)", None),
        73 => ("keyboard", "Fn 锁定", "已开启 (Fn Lock On)", None),
        93 => ("touchpad", "触控板", "状态已切换", None),
        106 => ("fan", "风扇模式", "Max-Q 静音", Some(45)),
        107 => ("fan", "风扇模式", "自定义曲线 (Custom)", None),
        112 => ("fan", "风扇模式", "自动 / 安静", None),
        123 => ("flexikey", "Flexikey 宏按键", "已切换开关 (Fn+Backspace)", None),
        129 => ("keyboard", "键盘背光", "亮度降低", None),
        130 => ("keyboard", "键盘背光", "亮度升高", None),
        133 | 134 => ("airplane", "飞行模式", "已切换无线射频状态", None),
        138 | 158 | 159 => ("keyboard", "键盘背光", "开关已切换", None),
        143 => ("fan", "风扇模式", "最大转速 (Max)", Some(100)),
        89 | 149 => ("app", "控制中心", "启动七彩虹控制中心", None),
        199 => ("lock", "Num Lock", "已关闭", None),
        200 => ("lock", "Num Lock", "已开启", None),
        201 => ("lock", "Caps Lock", "已关闭", None),
        202 => ("lock", "Caps Lock", "已开启", None),
        246 => ("camera", "摄像头", "已禁用 (Camera Off)", None),
        247 => ("camera", "摄像头", "已启用 (Camera On)", None),
        252 => ("touchpad", "触控板", "已禁用 (Touchpad Off)", None),
        253 => ("touchpad", "触控板", "已启用 (Touchpad On)", None),
        _ => ("info", "硬件快捷键", "收到 EC/WMI 事件", None),
    };

    OsdEvent {
        timestamp_ms,
        event_id,
        event_data,
        icon: icon.to_string(),
        title: title.to_string(),
        subtitle: subtitle.to_string(),
        value_pct,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_wmi_kbd_color_brg_encoding() {
        // Left zone (0xF0), pure red (255, 0, 0) -> 0xF000FF00
        let (cmd, val) = encode_wmi_kbd_zone_color(KBD_ZONE_LEFT, RgbColor::new(255, 0, 0), false);
        assert_eq!(cmd, 103);
        assert_eq!(val, 0xF000_FF00);

        // Mid zone (0xF1), pure green (0, 255, 0) -> 0xF10000FF
        let (_, val_g) = encode_wmi_kbd_zone_color(KBD_ZONE_MID, RgbColor::new(0, 255, 0), false);
        assert_eq!(val_g, 0xF100_00FF);

        // Right zone (0xF2), pure blue (0, 0, 255) unscaled -> 0xF2FF0000
        let (_, val_b) = encode_wmi_kbd_zone_color(KBD_ZONE_RIGHT, RgbColor::new(0, 0, 255), false);
        assert_eq!(val_b, 0xF2FF_0000);

        // Blue gamma-scaled 200/255 * 255 = 200 (0xC8)
        let (_, val_bs) = encode_wmi_kbd_zone_color(KBD_ZONE_RIGHT, RgbColor::new(0, 0, 255), true);
        assert_eq!(val_bs, 0xF2C8_0000);
    }

    #[test]
    fn test_fan_slope_and_block14_encoding() {
        let mut curves = FanCurveSet::default();
        curves.cpu = FanCurve4 {
            t1: 40,
            d1: 30,
            t2: 60,
            d2: 50,
            t3: 80,
            d3: 80,
            t4: 100,
            d4: 100,
        };
        let buf = encode_block14_fan_table(&curves);
        assert_eq!(buf[2], 60);
        assert_eq!(buf[3], 128); // round(50/100 * 255)
        assert_eq!(buf[4], 80);
        assert_eq!(buf[5], 204); // round(80/100 * 255)
        // R12 = round((50-30)/(60-40) * 2.55 * 16) = round(40.8) = 41
        let r12 = u16::from_be_bytes([buf[14], buf[15]]);
        assert_eq!(r12, 41);
    }

    #[test]
    fn test_energy_save_sequence() {
        let mut p = EnergySaveProfile::default();
        p.everyday = false;
        p.days_mask = 0x3E; // Mon..Fri
        p.schedule1_enabled = true;
        p.schedule1_start_hour = 9;
        p.schedule1_end_hour = 12;
        p.schedule2_enabled = true;
        p.schedule2_start_hour = 14;
        p.schedule2_end_hour = 17;
        p.discharge_limit_pct = 50;
        p.charge_limit_pct = 80;

        // Enabled: exactly 4 subcommands (0x01..=0x04), never 0x05 or 0x06
        let seq = encode_energy_save_sequence(&p, 1, 10, 30, 5, true);
        assert_eq!(seq.len(), 4);
        assert_eq!(
            seq[0],
            (CMD_ENERGY_SAVE, 0x0100_0000 | 5 | (30 << 6) | (10 << 12) | (1 << 17))
        );
        // Subcmd 0x02: byte0 = s1_days (0x3E), byte1 = s2_days (0x3E), NOT discharge_limit_pct
        assert_eq!(seq[1], (CMD_ENERGY_SAVE, 0x0200_3E3E));
        // Subcmd 0x03/0x04: exact end_hour without +1 offset
        assert_eq!(seq[2], (CMD_ENERGY_SAVE, 0x0300_0000 | (9 << 6) | (12 << 17)));
        assert_eq!(seq[3], (CMD_ENERGY_SAVE, 0x0400_0000 | (14 << 6) | (17 << 17)));

        // Disabled: clears day masks & schedule slots, still 4 commands (never touches FlexiCharger)
        let seq_off = encode_energy_save_sequence(&p, 1, 10, 30, 0, false);
        assert_eq!(seq_off.len(), 4);
        assert_eq!(seq_off[1], (CMD_ENERGY_SAVE, 0x0200_0000));
        assert_eq!(seq_off[2], (CMD_ENERGY_SAVE, 0x0300_0000));
        assert_eq!(seq_off[3], (CMD_ENERGY_SAVE, 0x0400_0000));

        // Partial schedule (only schedule1 enabled with everyday=true)
        p.everyday = true;
        p.schedule2_enabled = false;
        let seq_partial = encode_energy_save_sequence(&p, 0, 8, 0, 0, true);
        assert_eq!(seq_partial[1], (CMD_ENERGY_SAVE, 0x0200_00FF));
        assert_eq!(seq_partial[2], (CMD_ENERGY_SAVE, 0x0300_0000 | (9 << 6) | (12 << 17)));
        assert_eq!(seq_partial[3], (CMD_ENERGY_SAVE, 0x0400_0000));
    }

    #[test]
    fn test_gpu_mux_block4_encoding_and_query_parser() {
        // 1-based BIOS codes matching DSDT PK04(0x15/0x16)
        assert_eq!(GpuMuxMode::Integrated.to_bios_code(), 1);
        assert_eq!(GpuMuxMode::Discrete.to_bios_code(), 2);
        assert_eq!(GpuMuxMode::MsHybrid.to_bios_code(), 3);
        assert_eq!(GpuMuxMode::Dds.to_bios_code(), 4);

        assert_eq!(GpuMuxMode::try_from_u8(0), None);
        assert_eq!(GpuMuxMode::try_from_u8(1), Some(GpuMuxMode::Integrated));
        assert_eq!(GpuMuxMode::try_from_u8(2), Some(GpuMuxMode::Discrete));
        assert_eq!(GpuMuxMode::try_from_u8(3), Some(GpuMuxMode::MsHybrid));
        assert_eq!(GpuMuxMode::try_from_u8(4), Some(GpuMuxMode::Dds));
        assert_eq!(GpuMuxMode::try_from_u8(5), None);

        let q = encode_gpu_mux_query_block4();
        assert_eq!(q[0], 0x15);
        assert_eq!(q[1], 0x00);

        let set_hybrid = encode_gpu_mux_block4(GpuMuxMode::MsHybrid);
        assert_eq!(set_hybrid[0], 0x16);
        assert_eq!(set_hybrid[1], 3);

        // Real hardware X15 AT 22 response: [2, 6, 0, 0, 0, 0, 0, 0]
        let hw_buf = [2u8, 6, 0, 0, 0, 0, 0, 0];
        let (cur, supported) = parse_gpu_mux_query_block4(&hw_buf).unwrap();
        assert_eq!(cur, GpuMuxMode::Discrete);
        assert_eq!(supported, vec![GpuMuxMode::Discrete, GpuMuxMode::MsHybrid]);

        // Zero mask still includes current mode
        let zero_mask = [3u8, 0];
        assert_eq!(
            parse_gpu_mux_query_block4(&zero_mask),
            Some((GpuMuxMode::MsHybrid, vec![GpuMuxMode::MsHybrid]))
        );

        // Mask missing current mode appends current
        let missing_cur = [2u8, 0x04];
        assert_eq!(
            parse_gpu_mux_query_block4(&missing_cur),
            Some((GpuMuxMode::Discrete, vec![GpuMuxMode::MsHybrid, GpuMuxMode::Discrete]))
        );

        // Invalid current mode or short buffer rejected
        assert_eq!(parse_gpu_mux_query_block4(&[0u8, 0x06]), None);
        assert_eq!(parse_gpu_mux_query_block4(&[5u8, 0x06]), None);
        assert_eq!(parse_gpu_mux_query_block4(&[2u8]), None);
    }

    #[test]
    fn test_energy_star_mode_mapping() {
        assert_eq!(encode_energy_star_mode(PowerMode::Performance), (CMD_ENERGY_STAR_MODE, 0));
        assert_eq!(encode_energy_star_mode(PowerMode::Entertainment), (CMD_ENERGY_STAR_MODE, 0));
        assert_eq!(encode_energy_star_mode(PowerMode::PowerSaving), (CMD_ENERGY_STAR_MODE, 1));
        assert_eq!(encode_energy_star_mode(PowerMode::Quiet), (CMD_ENERGY_STAR_MODE, 2));
    }

    #[test]
    fn test_sbs_date_and_honest_defaults() {
        assert_eq!(format_sbs_date(0x550C), Some("2022-08-12".to_string()));
        assert_eq!(format_sbs_date(0x0000), None);
        assert_eq!(format_sbs_date(0xFFFF), None);

        let b7 = Block7Battery {
            manufacture_date: 0x550C,
            ..Default::default()
        };
        assert_eq!(b7.manufacture_date_str(), Some("2022-08-12".to_string()));

        let bat = BatteryState::default();
        assert!(!bat.present);
        assert!(!bat.cycle_count_known);
        assert_eq!(bat.cycle_count, 0);
        assert_eq!(bat.manufacture_date, None);
        assert_eq!(bat.verdict, BatteryHealthVerdict::NoBattery);
        assert!(bat.charge_limit_enabled);
        assert_eq!(bat.charge_start_pct, 70);
        assert_eq!(bat.charge_stop_pct, 80);

        let gpu = GpuOcState::default();
        assert!(!gpu.detected);
        assert!(!gpu.oc_supported);
        assert!(!gpu.dynamic_boost_supported);
        assert_eq!(gpu.oc_backend, "unavailable");
        assert_eq!(gpu.max_power_limit_w, 0.0);
        assert_eq!(gpu.core_offset_min_mhz, -200);
        assert_eq!(gpu.vram_offset_max_mhz, 1000);
    }

    #[test]
    fn test_block12_telemetry_parser() {
        let mut buf = [0u8; 256];
        // raw=500 -> RPM = 2156220 / 500 = 4312
        buf[2] = (500u16 >> 8) as u8;
        buf[3] = (500u16 & 0xFF) as u8;
        buf[16] = 128; // 50%
        buf[18] = 68;  // 68 C
        let t = parse_block12_telemetry(&buf).unwrap();
        assert_eq!(t.cpu_rpm, 4312);
        assert_eq!(t.cpu_duty_pct, 50);
        assert_eq!(t.cpu_temp_c, 68);
    }

    #[test]
    fn test_wmi_kbd_power_static_and_speed_encoding() {
        let (cmd_on, val_on) = encode_wmi_kbd_power(true, true, true, true, true, false);
        assert_eq!(cmd_on, 103);
        assert_ne!(val_on & (1 << 14), 0);
        assert_eq!(val_on, 0xE007_7007);

        let (cmd_off, val_off) = encode_wmi_kbd_power(false, true, true, true, true, false);
        assert_eq!(cmd_off, 103);
        assert_eq!(val_off, 0xE000_0000);

        assert_eq!(encode_wmi_kbd_static_mode(), (103, 0x0000_0007));
        assert_eq!(encode_wmi_kbd_speed(10), (103, 0xD000_9000));
    }
}
