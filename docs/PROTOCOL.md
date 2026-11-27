# Colorful / Clevo Control Center 3.0 (v3.77) Hardware Protocol Specification

This specification is derived directly from static analysis of the original Windows Control Center 3.0 v3.77 installer (`AcpiBridge.sys`, `InsydeDCHU.dll`, `perkey_api.dll`, `LineLEDAPI.dll`, and the 9 Control Center UWP modules).

---

## 1. ACPI `_DSM` Bridge Protocol (`ACPI\CLV0001`)

Windows routes all DCHU calls through `InsydeDCHU.dll` -> device interface `{86994c74-ad43-4812-b7e7-0c420b5c5fd7}` -> `AcpiBridge.sys` (`ACPI\CLV0001`).

### `_DSM` Calling Convention
- **ACPI Device HID**: `CLV0001` (secondary hotkey service HID: `CLV0002`)
- **Arg0 (UUID)**: `93f224e4-fbdc-4bbf-add6-db71bdc0afad`
  - Little-endian bytes: `e4 24 f2 93 dc fb bf 4b ad d6 db 71 bd c0 af ad`
- **Arg1 (Revision)**: `0` (`ACPI_TYPE_INTEGER`)
- **Arg2 (Function Index)**: `command` (`u32`, e.g., `4`, `7`, `12`, `13`, `14`, `16`, `17`, `103`, `118`, `121`, `122`)
- **Arg3 (Arguments)**: `ACPI_TYPE_PACKAGE` containing 1 element of `ACPI_TYPE_BUFFER` (length `256` bytes, zero-padded for getters or holding command payload for setters)
- **Return Value**:
  - `GetDCHU_Data_Integer(cmd)`: ACPI Integer (or Package[0] Integer)
  - `GetDCHU_Data_Buffer(cmd)`: ACPI Buffer (up to 256 bytes)
  - `SetDCHU_Data(cmd, buf, len)`: Copies `buf[0..len]` into 256-byte zero-padded Arg3 buffer, returns Integer or Buffer
  - `SetDCHU_DataEx(cmd, buf, len, out_buf)`: Same as `SetDCHU_Data`, copies returned ACPI Buffer into `out_buf[0..256]`

### Classic Clevo WMI Compatibility Channel
- **Method GUID**: `ABBC0F6D-8EA1-11D1-00A0-C90629100000` (ACPI method `WMBB(instance, method_id, arg_u32)`)
- **Event GUID**: `ABBC0F6B-8EA1-11D1-00A0-C90629100000` (on WMI notify, call `GetEvent` = method `0x01` / integer `1`; low byte = event code, high bytes = event data)

### Native `ACPI\CLV0001` Hotkey Notify Path (Verified on X15 AT 22 DSDT)
- On DCHU laptops where `DCHU.HKDR == 1` (activated via `CMD 70` / `0x46`), DSDT `NEVT` stores the key event into `DCHU.EVNT` and emits `Notify(DCHU, Arg1)` directly to `ACPI\CLV0001` instead of `WMI_`.
- The Linux kernel driver therefore registers `acpi_dev_install_notify_handler(adev, ACPI_ALL_NOTIFY, ...)` on `CLV0001` in addition to the legacy WMI `ABBC0F6B` notify handler.
- ACPI `_WAK` clears `DCHU.HKDR` on resume from sleep, so `colorful-ccd` re-invokes `CMD 70` (`GetEvent`/`Init`) on startup and `PrepareForSleep(false)` resume.

---

## 2. DCHU / WMI Command Reference

### 2.1 Feature Detection & Firmware Metadata
| Cmd (Dec) | Cmd (Hex) | Type | Description |
| :---: | :---: | :---: | :--- |
| `6` | `0x06` | Get Int | Read Webcam Hardware Switch State (`0`/`1`) |
| `9` | `0x09` | Get Int | Read Touchpad Hardware Switch State (`0`/`1`) |
| `16` | `0x10` | Get Int | UWP / Module Support Bitmap (bit 0: CC30, bit 1: Flexikey, bit 3/4: LED KB, bit 5: GPU OC, bit 6: CPU OC, bit 7: FanSpeed, bit 8: EnergySave, bit 9: BatteryUtility) |
| `17` | `0x11` | Get Buf (256) | OEM Info Package: `[2]=CustomerID`, `[13]=Misc`, `[208]=StopChargeLimit(0xD0)`, `[209]=StopDischargeLimit(0xD1)` |
| `18` | `0x12` | Get Buf (256) | Extended Platform Flags |
| `32` | `0x20` | Set Int | Set Flight Mode Hardware Switch (`0`/`1`) |
| `34` | `0x22` | Set Int | Set Webcam Hardware Switch (`0`/`1`) |
| `42` | `0x2A` | Set Int | Set Touchpad Hardware Switch (`0`/`1`) |
| `60` | `0x3C` | Get Int | Extended Hardware Feature Flags |
| `70` | `0x46` | Get Int | Initialize / Sync WMI & DCHU Hotkey Subsystem (`DCHU.HKDR = 1`) |
| `82` | `0x52` | Get Int | Core Capability Flags (Fan/Mode/KB/Mux) |
| `96` | `0x60` | Get Int | Extended Feature Flags (bit 11 = Lightbar support) |
| `119` | `0x77` | Get Int | Read Legacy FlexiCharger State (`bit 0 = enabled`, `byte 1 = start_pct`, `byte 2 = stop_pct`) |
| `122` | `0x7A` | Get Int | LED & Chassis Feature Flags (`bit 0 = Logo LED`) |

### 2.2 Power Modes & GPU MUX Switch
- **Set Power / Situational Mode**:
  - `SetWMI(121, subcmd=25, mode)` -> payload `[mode, 0, 0, 0x19]`
  - Mode values:
    - `0` = Quiet (安静)
    - `1` = Power Saving (省电)
    - `2` = Performance (性能; with DTT bit `0x40` -> `0x42` if supported)
    - `3` = Entertainment / Balanced (娱乐)
  - Energy Star legacy sync: `SetWMI(79, mode)`
- **GPU MUX Switch (Pre-Boot, Requires Reboot)**:
  - Legacy: `SetWMI(121, subcmd=11, mode)` -> `[mode, 0, 0, 0x0B]`
  - Modern (`GPUSwitch_new`): `SetWMIPackageEx(4, [0x16, mode, 0...])`
    - `0` = MSHybrid (混合输出)
    - `1` = Discrete GPU Only (独显直连)
    - `2` = Integrated GPU Only (纯核显，若硬件支持)

### 2.3 Fan Control, Telemetry & Anti-Dust
- **Block 12 Telemetry (`GetWMIPackage(12)`)**:
  - `CPU Fan Raw RPM`: `(buf[2] << 8) | buf[3]` -> `RPM = raw > 0 ? 2156220 / raw : 0` (when raw is EC tachometer period; values > 5000 or direct RPM clamped safely)
  - `GPU1 Fan Raw RPM`: `(buf[4] << 8) | buf[5]`
  - `GPU2 Fan Raw RPM`: `(buf[6] << 8) | buf[7]`
  - `CPU Fan Duty`: `buf[16]` (`0..255` -> `round(duty / 255 * 100)%`)
  - `CPU Remote Temp`: `buf[18]` (°C)
  - `GPU1 Fan Duty`: `buf[19]`, `GPU1 Temp`: `buf[21]`
  - `GPU2 Fan Duty`: `buf[22]`, `GPU2 Temp`: `buf[24]`
- **Block 13 Runtime Fan Table (`GetWMIPackage(13)`)**:
  - `buf[12]` = `FanCount` (1, 2, or 3)
  - `buf[14]` = `InitFanMode` (`5` indicates MaxQ support)
  - `buf[15]` = `KeyboardType` (`3/19/35/51/243` -> 3-zone/single-zone WMI; `6/22` -> full RGB/white; per-key detected via USB HID `048D:8910`)
  - `buf[43]` bit 1 = `CustomFanDisabled`
  - CPU Curve: `T1=buf[16], D1=buf[17], T2=buf[18], D2=buf[19], T3=buf[20], D3=buf[21]` (`T4=100, D4=100%`)
  - GPU1 Curve: `T1=buf[24], D1=buf[25], T2=buf[26], D2=buf[27], T3=buf[28], D3=buf[29]`
  - GPU2 Curve: `T1=buf[32], D1=buf[33], T2=buf[34], D2=buf[35], T3=buf[36], D3=buf[37]`
- **Block 14 Write Custom Fan Table (`SetWMIPackage(14, buf)`)**:
  - Monotonic enforcement: `D1 < D2 < D3 < D4 (100)` and `T1 < T2 < T3 < T4 (100)`
  - Slope formula: `R_ab = round((D_b - D_a) / (T_b - T_a) * 2.55 * 16.0)`
  - Layout:
    - `buf[2..5]`: CPU `T2, round(D2*2.55), T3, round(D3*2.55)`
    - `buf[6..9]`: GPU1 `T2, round(D2*2.55), T3, round(D3*2.55)`
    - `buf[10..13]`: GPU2 `T2, round(D2*2.55), T3, round(D3*2.55)`
    - `buf[14..19]`: CPU `R12_hi, R12_lo, R23_hi, R23_lo, R34_hi, R34_lo`
    - `buf[20..25]`: GPU1 `R12..R34` (big-endian u16)
    - `buf[26..31]`: GPU2 `R12..R34` (big-endian u16)
- **Fan Mode (`SetWMI(121, subcmd=1, mode)`)**:
  - `0` = Auto, `1` = Max, `3` = Silent, `5` = MaxQ, `6` = Custom, `7` = Turbo
- **Fan Speed Offset (`SetWMI(121, subcmd=14, val)`)**:
  - `val = round(255 * offset_pct / 100)`
- **Anti-Dust Fan**:
  - Trigger now: `SetWMI(121, subcmd=41, 1)` (only when current fan duty <= 50%)
  - Schedule: `SetWMI(121, subcmd=40, day_mask | (resume_bit << 7) | (hour << 8))`
  - Read running status: `SetWMIPackageEx(4, [1, 163, 0, 0, 0, 0, 184, ...])` -> `out[1]`

### 2.4 Battery Diagnostics, FlexiCharger & Energy Save
- **Battery Package 7 (`GetWMIPackage(7)`)**:
  - `u16 LE`: `[0..1]=version`, `[2..3]=ManufacturerDate`, `[4..5]=CycleCount`, `[6..7]=FullChargeCapacity`, `[8..9]=DesignCapacity`, `[10..11]=BatteryStatus` (bit 4 = full discharge, bit 5 = full charge), `[12..15]=PFStatus`, `[16..19]=OperationStatus`, `[20]=StopChargingThreshold`.
- **Battery Refresh / Calibration**:
  - AC Off (force discharge): `SetWMI(121, subcmd=28, 0|1)`
  - Battery Refresh flag: `SetWMI(121, subcmd=29, 0|1)`
  - FlexiDischarge flag: `SetWMI(118, subcmd=7, 0|1)`
- **Energy Save & Charge Threshold (`CMD = 118` / `0x76`)**:
  - Sync RTC time: `0x01000000 | sec | (min << 6) | (hour << 12) | (dow << 17)`
  - Days & Discharge Limit: `0x02000000 | day_mask | (discharge_limit << 8)` (`0xFF` = Everyday)
  - Schedule 1: `0x03000000 | (start_hr << 6) | ((end_hr + 1) << 17)` (or `0x03000000` disabled)
  - Schedule 2: `0x04000000 | (start_hr << 6) | ((end_hr + 1) << 17)` (or `0x04000000` disabled)
  - Enable/Disable Energy Save: `0x05000001` (enable) / `0x05000000` (disable)
  - Charge Thresholds (start/stop): `0x06000000 | start_pct | (stop_pct << 8)`
- **Modern FlexiCharger (`SetWMIPackageEx(4, ...)`) + Commit (`CMD 118`) + Readback (`CMD 0x77`)**:
  - Block 4 payload: `[0x1F, enable, start_pct, stop_pct, 0...]`
  - Follow with `CMD 118`: `0x06000000 | start_pct | (stop_pct << 8)` and commit/save trigger `0x05000001` (enable) / `0x05000000` (disable), then verify via `GetInt(0x77)`.

### 2.5 Keyboard Backlight & Lightbar Protocols
#### A. WMI Single-Zone / 3-Zone Keyboard (`CMD = 103` / `0x67`)
All values are packed as little-endian `u32`:
- **Brightness**: `0xF4000000 | level_val` (levels 1..4 -> `47, 95, 143, 191`; 0 = off)
- **On/Off & Zone Enables**: `0xE0000000 | flags` (DSDT extracts `Local1 = (ARGS >> 14) & 0x1F`)
  - ON: `0xE0000007 | (1 << 12) | (logo << 13) | (1 << 14) | (bar << 15) | (left << 16) | (mid << 17) | (right << 18)` (master enable bit `14` is required on X15 AT 22 DSDT)
  - OFF: `0xE0000000` (`Local1 == 0` shuts down all zones)
- **Exit Dynamic Animation -> Static Mode (`FCMD = 0xC2`)**: `0x00000007` (must be sent before setting static zone colors after `Dance`/`Breath`/`Cycle`)
- **Animation Speed (`1..=10`)**: `0xD0000000 | (((speed.clamp(1, 10) - 1) as u32) << 12)`
- **Zone Color (BRG channel order!)**: `(zone << 24) | (B << 16) | (R << 8) | G`
  - `zone`: `0xF0`=Left/All, `0xF1`=Mid, `0xF2`=Right, `0xF3`=Lightbar, `0xF6`=Logo
  - Note: For single-zone RGB (`type 6 / 22`), white balance scales R by `180/255` and B by `200/255`; for 3-zone keyboards (`type 3/...`), B is gamma-scaled `200/255`.
- **Built-in Effects**:
  - Breath: `0x1002A000` (sent after setting zone colors)
  - Cycle: `0x33010000`
  - Random: `0x70000000`
  - Dance: `0x80000000`
  - Tempo: `0x90000000`
  - Flash: `0xA0000000`
  - Wave: `0xB0000000`
- **Keyboard Sleep Timer (`CMD = 121`)**:
  - Enable: `0x180000FF | (seconds << 8)`
  - Disable: `0x18000000`
- **Override Boot Effect (`CMD = 121`)**:
  - `0x1E000000 | enable`

#### B. USB HID Per-Key RGB Keyboard (`VID 0x048D, PID 0x8910` — ITE 8910)
- **Transport**: 16-byte HID Feature Report (`HIDIOCSFEATURE`), byte 0 = Report ID `0xCC`
- **Frame**: `[0xCC, b0, b1, b2, b3, b4, ...]`
  - Brightness / Power: `[0xCC, 0x09, level_or_0, speed, 0, 0, ...]`
  - Clear All: `[0xCC, 0x00, 0x0C, 0, 0, 0, ...]`
  - Static Mode Init: `[0xCC, 0x00, 0x04, 0, 0, 0, ...]`
  - Set Key Static Color: `[0xCC, 0x01, key_index, R, G, B, ...]`
  - Hardware Effects: `[0xCC, 0x15, effect_id, R, G, B, ...]` (`effect_id` 113..120 rainbow/preset, 161..166 custom color)
  - Ripple / Reactive: `[0xCC, 0x07|0x08, mode_or_0xFF, R_or_speed, G, B, ...]`
  - Boot Effect Override: `[0xCC, 0x20, enable, 0, 0, 0, ...]`

#### C. USB HID Lightbar / LOGO (`VID 0x048D, PID 0x8297` — ITE 8297)
- **Transport**: 64-byte HID Feature Report (`HIDIOCSFEATURE`), byte 0 = Report ID `0xCC`, byte 1 = `cmd`, bytes `2..63` = payload
  - Brightness / Off: `cmd = 0xBF (191)`, `data[0] = level (0 = off)`
  - Static: `cmd = 0xB0 (176)`, `data = [0, speed, R, G, B, ...]`
  - Breath: `cmd = 0xB2 (178)`, `data = [submode, speed, R, G, B, ...]`
  - Blink: `cmd = 0xB3 (179)`, `data = [submode, speed, R, G, B, ...]`
  - Meteor: `cmd = 0xB5 (181)`, `data = [submode, speed, R, G, B, ...]`

### 2.6 Fn Hotkey WMI Event Codes (`ABBC0F6B` -> `GetEvent`)
| Event (Dec) | Hex | Meaning |
| :---: | :---: | :--- |
| `57` | `0x39` | Cycle Keyboard RGB Color |
| `58` | `0x3A` | Fan Turbo Mode |
| `64` | `0x40` | Anti-Dust Fan Running |
| `72` / `73` | `0x48` / `0x49` | Fn Lock Disabled / Enabled |
| `106` / `107` / `112` / `143` | `0x6A` / `0x6B` / `0x70` / `0x8F` | Fan Mode MaxQ / Custom / Auto-Silent / Max |
| `123` | `0x7B` | Toggle Flexikey (`Fn+Backspace`) |
| `129` / `130` | `0x81` / `0x82` | Keyboard Backlight Brightness Down / Up |
| `133` | `0x85` | Airplane Mode Toggle |
| `138` / `158` / `159` | `0x8A` / `0x9E` / `0x9F` | Keyboard Backlight Toggle / Cycle |
| `89` / `149` | `0x59` / `0x95` | Launch Control Center / Gauge Hotkey |
| `199` / `200` | `0xC7` / `0xC8` | NumLock Off / On |
| `201` / `202` | `0xC9` / `0xCA` | CapsLock Off / On |
| `203` / `204` | `0xCB` / `0xCC` | ScrollLock Off / On |
| `246` / `247` | `0xF6` / `0xF7` | Camera Off / On |
| `252` / `253` / `93` | `0xFC` / `0xFD` / `0x5D` | Touchpad Off / On / I2C Touchpad Toggle |
