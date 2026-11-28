import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';

export interface RgbColor { r: number; g: number; b: number; }
export interface WriteVerifyResult {
  ok: boolean;
  verified: boolean;
  message: string;
  readback_value?: string | null;
}

export type ToastKind = 'ok' | 'warn' | 'err';

export interface ToastItem {
  id: number;
  kind: ToastKind;
  message: string;
  detail?: string;
}

export interface FanCurve4 {
  t1: number; d1: number;
  t2: number; d2: number;
  t3: number; d3: number;
  t4: number; d4: number;
}

export interface FanCurveSet {
  cpu: FanCurve4;
  gpu1: FanCurve4;
  gpu2: FanCurve4;
}

export interface AntiDustConfig {
  running: boolean;
  scheduler_enabled: boolean;
  run_on_resume: boolean;
  day_mask: number;
  hour: number;
}

export interface LightbarState {
  enabled: boolean;
  brightness: number;
  speed: number;
  effect: string;
  color: RgbColor;
}

export interface LedProfile {
  name: string;
  effect: string;
  brightness: number;
  speed: number;
  direction: number;
  left: RgbColor;
  mid: RgbColor;
  right: RgbColor;
  logo: RgbColor;
  per_key_colors: Record<number, RgbColor>;
}

export interface KeyboardLedState {
  enabled: boolean;
  hardware_type: string;
  effect: string;
  brightness: number;
  speed: number;
  direction: number;
  zone_all_linked: boolean;
  left: RgbColor;
  mid: RgbColor;
  right: RgbColor;
  logo: RgbColor;
  zone_left_enabled: boolean;
  zone_mid_enabled: boolean;
  zone_right_enabled: boolean;
  zone_logo_enabled: boolean;
  per_key_colors: Record<number, RgbColor>;
  sleep_timer_enabled: boolean;
  sleep_timer_secs: number;
  override_boot_effect: boolean;
  lightbar: LightbarState;
  saved_profiles: LedProfile[];
}

export interface EnergySaveProfile {
  name: string;
  everyday: boolean;
  days_mask: number;
  schedule1_enabled: boolean;
  schedule1_start_hour: number;
  schedule1_end_hour: number;
  schedule2_enabled: boolean;
  schedule2_start_hour: number;
  schedule2_end_hour: number;
  battery_auto: boolean;
  discharge_limit_pct: number;
  charge_limit_pct: number;
}

export interface OsdEvent {
  timestamp_ms: number;
  event_id: number;
  event_data: number;
  icon: string;
  title: string;
  subtitle: string;
  value_pct?: number | null;
}

export interface CpuOcApplyRequest {
  pl1_w: number;
  pl2_w: number;
  tau_s: number;
  turbo_enabled: boolean;
  freq_limit_mhz: number;
  epp_preference: string;
  core_voltage_offset_mv: number;
  cache_voltage_offset_mv: number;
  igpu_voltage_offset_mv: number;
  risk_acknowledged: boolean;
}

export interface MacroStep { key: string; is_press: boolean; delay_ms: number; }
export type KeyAction =
  | { kind: 'remap_key'; target_key: string }
  | { kind: 'text_macro'; text: string }
  | { kind: 'recorded_macro'; steps: MacroStep[]; enable_delay: boolean }
  | { kind: 'launch_app'; command: string }
  | { kind: 'disable' };

export interface KeyBinding { trigger_key: string; is_mouse: boolean; action: KeyAction; }
export interface FlexikeyProfile { name: string; bindings: KeyBinding[]; }
export interface FlexikeyState {
  enabled: boolean;
  keyboard_hook_active: boolean;
  mouse_hook_active: boolean;
  active_profile_idx: number;
  profiles: FlexikeyProfile[];
  heatmap_enabled: boolean;
  heatmap: Record<string, number>;
  emergency_chord: string;
}

export type GpuMuxMode = 'integrated' | 'discrete' | 'ms_hybrid' | 'dds';

export interface FullControlCenterState {
  capabilities: {
    backend_mode: string;
    dmi_vendor: string;
    dmi_product: string;
    dmi_board: string;
    dmi_bios_version: string;
    cpu_model: string;
    gpu_model: string;
    fan_count: number;
    support_custom_fan: boolean;
    support_maxq: boolean;
    support_fan_offset: boolean;
    support_antidust: boolean;
    support_mux_switch: boolean;
    keyboard_type: string;
    has_lightbar: boolean;
    has_logo_led: boolean;
    write_guard_active: boolean;
    write_guard_reason: string;
    support_battery_refresh?: boolean;
    supported_mux_modes: GpuMuxMode[];
    support_silent_fan: boolean;
    prime_profile?: string | null;
  };
  telemetry: {
    timestamp_ms: number;
    cpu_temp_c: number; cpu_ec_temp_c: number; cpu_usage_pct: number; cpu_freq_mhz: number; cpu_power_w: number;
    gpu_temp_c: number; gpu_ec_temp_c: number; gpu_usage_pct: number; gpu_core_mhz: number; gpu_vram_mhz: number; gpu_power_w: number;
    gpu_vram_used_mb: number; gpu_vram_total_mb: number;
    ram_used_mb: number; ram_total_mb: number; ram_usage_pct: number;
    disk_read_mbs: number; disk_write_mbs: number;
    fan_cpu_rpm: number; fan_cpu_duty_pct: number;
    fan_gpu1_rpm: number; fan_gpu1_duty_pct: number;
    fan_gpu2_rpm: number; fan_gpu2_duty_pct: number;
    ac_online: boolean; battery_pct: number; total_system_power_w: number;
  };
  power_mode: 'quiet' | 'power_saving' | 'performance' | 'entertainment';
  gpu_mux_mode: GpuMuxMode;
  pending_gpu_mux_mode?: GpuMuxMode | null;
  gpu_mux_error?: string | null;
  skin_color_idx: number;
  language: string;
  devices: {
    touchpad_enabled: boolean;
    camera_enabled: boolean;
    airplane_mode: boolean;
    left_win_key_disabled: boolean;
    fn_lock_enabled: boolean;
    win_fn_swapped: boolean;
    screen_brightness_pct: number;
  };
  fan: {
    mode: 'auto' | 'max' | 'silent' | 'max_q' | 'custom' | 'turbo';
    offset_pct: number;
    curves: FanCurveSet;
    default_curves: FanCurveSet;
    antidust: AntiDustConfig;
    software_curve_fallback: boolean;
  };
  keyboard_led: KeyboardLedState;
  battery: {
    present: boolean; ac_online: boolean; status: string;
    capacity_pct: number; health_pct: number;
    design_capacity_mwh: number; full_charge_capacity_mwh: number; energy_now_mwh: number;
    voltage_mv: number; power_w: number; cycle_count: number;
    cycle_count_known: boolean;
    manufacture_date?: string | null;
    verdict: string;
    charge_limit_enabled: boolean; charge_mode: string;
    charge_start_pct: number; charge_stop_pct: number;
    valid_start_steps: number[]; valid_stop_steps: number[];
    refresh_stage: string; refresh_elapsed_secs: number; last_refresh_date?: string | null;
  };
  energy_save: {
    utility_running: boolean; locked: boolean; active_profile_idx: number;
    profiles: EnergySaveProfile[];
    power_plan: string; low_refresh_rate_enabled: boolean;
    current_refresh_rate_hz: number; available_refresh_rates_hz: number[];
    power_history_sec: { timestamp_ms: number; watts: number; ac_online: boolean }[];
    power_history_min: { timestamp_ms: number; watts: number; ac_online: boolean }[];
  };
  fn_osd: {
    osd_enabled: boolean; osd_duration_ms: number; osd_position: string;
    recent_events: OsdEvent[];
  };
  flexikey: FlexikeyState;
  cpu_oc: {
    vendor: string; model_name: string; cores: number; threads: number;
    pl1_w: number; pl2_w: number; tau_s: number;
    pl1_min_w: number; pl1_max_w: number; pl2_min_w: number; pl2_max_w: number;
    rapl_writable: boolean;
    core_voltage_offset_mv: number; cache_voltage_offset_mv: number; igpu_voltage_offset_mv: number;
    voltage_offset_min_mv: number; voltage_offset_max_mv: number;
    undervolt_supported: boolean; undervolt_lock_reason: string;
    turbo_enabled: boolean; freq_limit_mhz: number; freq_min_mhz: number; freq_max_mhz: number;
    epp_preference: string; risk_acknowledged: boolean;
  };
  gpu_oc: {
    detected: boolean; gpu_name: string; driver_version: string; vbios_version: string;
    pstate: string; core_clock_mhz: number; vram_clock_mhz: number; base_clock_mhz: number; boost_clock_mhz: number;
    temp_c: number; max_temp_c: number; util_pct: number; power_w: number;
    default_power_limit_w: number; current_power_limit_w: number; max_power_limit_w: number;
    core_offset_mhz: number; vram_offset_mhz: number;
    core_offset_min_mhz: number; core_offset_max_mhz: number;
    vram_offset_min_mhz: number; vram_offset_max_mhz: number;
    oc_supported: boolean; oc_backend: string;
    dynamic_boost_supported: boolean; nvidia_powerd_active: boolean; nvidia_dbus_installed: boolean;
    risk_acknowledged: boolean;
  };
}

export const POWER_MODE_LABELS: Record<FullControlCenterState['power_mode'], string> = {
  power_saving: '省电模式',
  quiet: '安静模式',
  entertainment: '娱乐均衡',
  performance: '性能模式',
};

export const FAN_MODE_LABELS: Record<FullControlCenterState['fan']['mode'], string> = {
  auto: '自动',
  max: '最大转速',
  silent: '静音',
  max_q: '低噪节能',
  custom: '自定义曲线',
  turbo: '狂暴强冷',
};

export const GPU_MUX_LABELS: Record<GpuMuxMode, string> = {
  ms_hybrid: '混合输出',
  discrete: '独显直连',
  integrated: '纯核显',
  dds: '动态混合 (DDS)',
};

export type SceneId = 'quiet_office' | 'daily_balanced' | 'full_gaming' | 'battery_endurance';

export interface ScenePreset {
  id: SceneId;
  title: string;
  desc: string;
  tag: string;
  powerModeId: number;
  powerModeKey: FullControlCenterState['power_mode'];
  fanModeId: number;
  fanModeKey: FullControlCenterState['fan']['mode'];
  preferLowRefreshRate: boolean;
}

export const SCENES: readonly ScenePreset[] = [
  {
    id: 'quiet_office',
    title: '静音办公',
    desc: '安静模式 + 自动温控，专注低噪',
    tag: '低噪',
    powerModeId: 0,
    powerModeKey: 'quiet',
    fanModeId: 0,
    fanModeKey: 'auto',
    preferLowRefreshRate: false,
  },
  {
    id: 'daily_balanced',
    title: '日常均衡',
    desc: '娱乐均衡 + 自动温控，流畅省心',
    tag: '均衡',
    powerModeId: 3,
    powerModeKey: 'entertainment',
    fanModeId: 0,
    fanModeKey: 'auto',
    preferLowRefreshRate: false,
  },
  {
    id: 'full_gaming',
    title: '满血游戏',
    desc: '性能模式 + 自动强效调速，火力全开',
    tag: '性能',
    powerModeId: 2,
    powerModeKey: 'performance',
    fanModeId: 0,
    fanModeKey: 'auto',
    preferLowRefreshRate: false,
  },
  {
    id: 'battery_endurance',
    title: '离电长续航',
    desc: '省电模式 + 自动温控 + 60Hz 低刷',
    tag: '续航',
    powerModeId: 1,
    powerModeKey: 'power_saving',
    fanModeId: 0,
    fanModeKey: 'auto',
    preferLowRefreshRate: true,
  },
];

export function matchActiveScene(state: FullControlCenterState): SceneId | null {
  if (state.fan.mode !== 'auto') return null;
  for (const scene of SCENES) {
    if (state.power_mode !== scene.powerModeKey) continue;
    if (scene.preferLowRefreshRate) {
      const has60 = state.energy_save.available_refresh_rates_hz.includes(60);
      if (has60 && !state.energy_save.low_refresh_rate_enabled && state.energy_save.current_refresh_rate_hz > 65) {
        return null;
      }
    } else if (state.energy_save.low_refresh_rate_enabled) {
      return null;
    }
    return scene.id;
  }
  return null;
}

export function formatError(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

/** Clamp an unknown numeric value to an integer within [min, max], returning fallback on empty/NaN/non-finite inputs. */
export function clampInt(value: unknown, min: number, max: number, fallback: number): number {
  const lo = Math.min(min, max);
  const hi = Math.max(min, max);
  const safeFallback = Math.min(hi, Math.max(lo, Math.round(Number.isFinite(fallback) ? fallback : lo)));
  if (value === null || value === undefined || typeof value === 'boolean') return safeFallback;
  if (typeof value === 'string' && value.trim() === '') return safeFallback;
  const num = typeof value === 'number' ? value : Number(value);
  if (!Number.isFinite(num)) return safeFallback;
  return Math.min(hi, Math.max(lo, Math.round(num)));
}

// 10 original skin accent colors extracted from oem.ini [CustomSkinColor]
export const SKIN_PALETTE: { idx: number; name: string; hex: string; rgb: string }[] = [
  { idx: 1, name: '天青蓝', hex: '#00A8FF', rgb: '0, 168, 255' },
  { idx: 2, name: '星际洋红', hex: '#FF00D2', rgb: '255, 0, 210' },
  { idx: 3, name: '熔岩绯红', hex: '#FF006C', rgb: '255, 0, 108' },
  { idx: 4, name: '疾风烈红', hex: '#FF2E2E', rgb: '255, 46, 46' },
  { idx: 5, name: '炽焰橙', hex: '#FF7200', rgb: '255, 114, 0' },
  { idx: 6, name: '琥珀金', hex: '#FFEA00', rgb: '255, 234, 0' },
  { idx: 7, name: '酸橙绿', hex: '#A2FF00', rgb: '162, 255, 0' },
  { idx: 8, name: '极光绿', hex: '#3CFF00', rgb: '60, 255, 0' },
  { idx: 9, name: '冰川青', hex: '#00FFE4', rgb: '0, 255, 228' },
  { idx: 10, name: '深海蓝', hex: '#0066E4', rgb: '0, 102, 228' },
];

export const isTauri = () => typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;

async function invokeJson<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  const raw = await invoke<string>(cmd, args);
  const parsed: T = JSON.parse(raw);
  return parsed;
}

export const ccApi = {
  getFullState: () => invokeJson<FullControlCenterState>('get_full_state'),
  getTelemetry: () => invokeJson<FullControlCenterState['telemetry']>('get_telemetry'),
  setPowerMode: (mode: number) => invokeJson<WriteVerifyResult>('set_power_mode', { mode }),
  setGpuMuxMode: (mode: number) => invokeJson<WriteVerifyResult>('set_gpu_mux_mode', { mode }),
  clearGpuMuxError: async (): Promise<WriteVerifyResult> => {
    if (!isTauri()) {
      return { ok: true, verified: true, message: '已清除显卡输出模式提示（预览模式）' };
    }
    return invokeJson<WriteVerifyResult>('clear_gpu_mux_error');
  },
  setDeviceToggles: (toggles: FullControlCenterState['devices']) =>
    invokeJson<WriteVerifyResult>('set_device_toggles', { json: JSON.stringify(toggles) }),
  setUiPreferences: (skinColorIdx: number, language: string) =>
    invoke<boolean>('set_ui_preferences', { skinColorIdx, language }),
  setFanMode: (mode: number) => invokeJson<WriteVerifyResult>('set_fan_mode', { mode }),
  setFanOffset: (offsetPct: number) => invokeJson<WriteVerifyResult>('set_fan_offset', { offsetPct }),
  setFanCurves: (curves: FanCurveSet) =>
    invokeJson<WriteVerifyResult>('set_fan_curves', { curvesJson: JSON.stringify(curves) }),
  runAntidustNow: () => invokeJson<WriteVerifyResult>('run_antidust_now'),
  setAntidustSchedule: (cfg: AntiDustConfig) =>
    invokeJson<WriteVerifyResult>('set_antidust_schedule', { cfgJson: JSON.stringify(cfg) }),
  setKeyboardLed: (state: KeyboardLedState) =>
    invokeJson<WriteVerifyResult>('set_keyboard_led', { stateJson: JSON.stringify(state) }),
  setChargeLimits: (enabled: boolean, mode: string, startPct: number, stopPct: number) =>
    invokeJson<WriteVerifyResult>('set_charge_limits', { enabled, mode, startPct, stopPct }),
  startBatteryRefresh: () => invokeJson<WriteVerifyResult>('start_battery_refresh'),
  stopBatteryRefresh: () => invokeJson<WriteVerifyResult>('stop_battery_refresh'),
  setEnergySaveConfig: (running: boolean, locked: boolean, activeIdx: number, profiles: EnergySaveProfile[], powerPlan: string) =>
    invokeJson<WriteVerifyResult>('set_energy_save_config', {
      running, locked, activeIdx, profilesJson: JSON.stringify(profiles), powerPlan,
    }),
  setLowRefreshRate: (enable: boolean) => invokeJson<WriteVerifyResult>('set_low_refresh_rate', { enable }),
  setFnOsdConfig: (enabled: boolean, durationMs: number, position: string) =>
    invoke<boolean>('set_fn_osd_config', { enabled, durationMs, position }),
  triggerTestFnEvent: (rawCode: number) => invokeJson<OsdEvent>('trigger_test_fn_event', { rawCode }),
  setFlexikeyState: (state: FlexikeyState) =>
    invokeJson<WriteVerifyResult>('set_flexikey_state', { stateJson: JSON.stringify(state) }),
  clearFlexikeyHeatmap: () => invoke<boolean>('clear_flexikey_heatmap'),
  simulateFlexikeyHit: (keyName: string) => invoke<boolean>('simulate_flexikey_hit', { keyName }),
  applyCpuOc: (req: CpuOcApplyRequest) =>
    invokeJson<WriteVerifyResult>('apply_cpu_oc', { reqJson: JSON.stringify(req) }),
  applyGpuOc: (coreOffsetMhz: number, vramOffsetMhz: number, riskAcknowledged: boolean) =>
    invokeJson<WriteVerifyResult>('apply_gpu_oc', { coreOffsetMhz, vramOffsetMhz, riskAcknowledged }),
  fixGpuDynamicBoost: () => invokeJson<WriteVerifyResult>('fix_gpu_dynamic_boost'),
  getAutostartEnabled: () => invoke<boolean>('get_autostart_enabled'),
  setAutostartEnabled: (enabled: boolean) => invoke<boolean>('set_autostart_enabled', { enabled }),
  onOsdEvent: (cb: (ev: OsdEvent) => void) =>
    listen<string>('osd-event', (e) => {
      try {
        const parsed: OsdEvent = JSON.parse(e.payload);
        cb(parsed);
      } catch {
        /* ignore malformed event */
      }
    }),
  onStateChanged: (cb: () => void) =>
    listen('state-changed', () => {
      cb();
    }),
};

export async function applyScene(
  sceneId: SceneId,
  currentState?: FullControlCenterState,
): Promise<WriteVerifyResult> {
  const scene = SCENES.find((item) => item.id === sceneId);
  if (!scene) {
    return { ok: false, verified: false, message: '未找到对应的场景配置' };
  }

  const powerRes = await ccApi.setPowerMode(scene.powerModeId);
  if (!powerRes.ok) {
    return {
      ok: false,
      verified: false,
      message: `切换「${scene.title}」失败：${powerRes.message}`,
    };
  }

  let fanRes: WriteVerifyResult;
  try {
    fanRes = await ccApi.setFanMode(scene.fanModeId);
  } catch (err: unknown) {
    return {
      ok: false,
      verified: false,
      message: `切换「${scene.title}」失败：电源模式已切换但后续步骤失败，状态未完全同步（风扇调速异常：${formatError(err)}）`,
    };
  }
  if (!fanRes.ok) {
    return {
      ok: false,
      verified: false,
      message: `切换「${scene.title}」失败：电源模式已切换但后续步骤失败，状态未完全同步（${fanRes.message}）`,
    };
  }

  let refreshSuffix = '';
  let refreshVerified = true;

  let state: FullControlCenterState;
  try {
    state = currentState ?? (await ccApi.getFullState());
  } catch (err: unknown) {
    return {
      ok: false,
      verified: false,
      message: `切换「${scene.title}」失败：电源模式已切换但后续步骤失败，状态未完全同步（读取刷新率状态失败：${formatError(err)}）`,
    };
  }

  if (scene.preferLowRefreshRate) {
    if (state.energy_save.available_refresh_rates_hz.includes(60)) {
      let refreshRes: WriteVerifyResult;
      try {
        refreshRes = await ccApi.setLowRefreshRate(true);
      } catch (err: unknown) {
        return {
          ok: false,
          verified: false,
          message: `切换「${scene.title}」失败：电源模式已切换但后续步骤失败，状态未完全同步（切换 60Hz 低刷失败：${formatError(err)}）`,
        };
      }
      if (!refreshRes.ok) {
        return {
          ok: false,
          verified: false,
          message: `切换「${scene.title}」失败：电源模式已切换但后续步骤失败，状态未完全同步（${refreshRes.message}）`,
        };
      }
      refreshSuffix = '，屏幕已切换至 60Hz';
      refreshVerified = refreshRes.verified;
    }
  } else if (state.energy_save.low_refresh_rate_enabled) {
    let refreshRes: WriteVerifyResult;
    try {
      refreshRes = await ccApi.setLowRefreshRate(false);
    } catch (err: unknown) {
      return {
        ok: false,
        verified: false,
        message: `切换「${scene.title}」失败：电源模式已切换但后续步骤失败，状态未完全同步（恢复高刷新率失败：${formatError(err)}）`,
      };
    }
    if (!refreshRes.ok) {
      return {
        ok: false,
        verified: false,
        message: `切换「${scene.title}」失败：电源模式已切换但后续步骤失败，状态未完全同步（${refreshRes.message}）`,
      };
    }
    refreshSuffix = '，已恢复高刷新率';
    refreshVerified = refreshRes.verified;
  }

  const allVerified = powerRes.verified && fanRes.verified && refreshVerified;
  return {
    ok: true,
    verified: allVerified,
    message: `已切换至「${scene.title}」场景${refreshSuffix}`,
  };
}
