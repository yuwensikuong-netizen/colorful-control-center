<script setup lang="ts">
import { computed, onUnmounted, ref, watch } from 'vue';
import type { FullControlCenterState, KeyboardLedState, LedProfile, RgbColor, WriteVerifyResult } from '../api/ipc';
import { ccApi, clampInt, formatError } from '../api/ipc';

const props = defineProps<{ state: FullControlCenterState }>();
const emit = defineEmits<{
  (e: 'status', res: WriteVerifyResult, options?: { silentToast?: boolean }): void;
  (e: 'refresh'): void;
  (e: 'dirty-change', dirty: boolean): void;
}>();

function cloneRgb(c: RgbColor): RgbColor {
  return { r: c.r, g: c.g, b: c.b };
}

function clonePerKey(map: Record<number, RgbColor>): Record<number, RgbColor> {
  const out: Record<number, RgbColor> = {};
  for (const key of Object.keys(map)) {
    const idx = Number(key);
    if (!Number.isNaN(idx) && map[idx]) {
      out[idx] = cloneRgb(map[idx]);
    }
  }
  return out;
}

function cloneProfile(p: LedProfile): LedProfile {
  return {
    name: p.name,
    effect: p.effect,
    brightness: p.brightness,
    speed: p.speed,
    direction: p.direction,
    left: cloneRgb(p.left),
    mid: cloneRgb(p.mid),
    right: cloneRgb(p.right),
    logo: cloneRgb(p.logo),
    per_key_colors: clonePerKey(p.per_key_colors),
  };
}

function cloneLedState(s: KeyboardLedState): KeyboardLedState {
  return {
    enabled: s.enabled,
    hardware_type: s.hardware_type,
    effect: s.effect,
    brightness: s.brightness,
    speed: s.speed,
    direction: s.direction,
    zone_all_linked: s.zone_all_linked,
    left: cloneRgb(s.left),
    mid: cloneRgb(s.mid),
    right: cloneRgb(s.right),
    logo: cloneRgb(s.logo),
    zone_left_enabled: s.zone_left_enabled,
    zone_mid_enabled: s.zone_mid_enabled,
    zone_right_enabled: s.zone_right_enabled,
    zone_logo_enabled: s.zone_logo_enabled,
    per_key_colors: clonePerKey(s.per_key_colors),
    sleep_timer_enabled: s.sleep_timer_enabled,
    sleep_timer_secs: s.sleep_timer_secs,
    override_boot_effect: s.override_boot_effect,
    lightbar: {
      enabled: s.lightbar.enabled,
      brightness: s.lightbar.brightness,
      speed: s.lightbar.speed,
      effect: s.lightbar.effect,
      color: cloneRgb(s.lightbar.color),
    },
    saved_profiles: s.saved_profiles.map(cloneProfile),
  };
}

function clampSleepTimer(): number {
  const fallback = clampInt(props.state.keyboard_led.sleep_timer_secs, 15, 3600, 300);
  const safe = clampInt(draft.value.sleep_timer_secs, 15, 3600, fallback);
  draft.value.sleep_timer_secs = safe;
  return safe;
}

function onSleepTimerBlur() {
  clampSleepTimer();
  if (JSON.stringify(draft.value) === lastSynced) {
    dirty.value = false;
    liveSaved.value = true;
  }
}

function onSleepTimerChange() {
  clampSleepTimer();
  scheduleApplyLed();
}

function clampBrightnessAndSpeed() {
  draft.value.brightness = clampInt(draft.value.brightness, 0, 4, props.state.keyboard_led.brightness);
  draft.value.speed = clampInt(draft.value.speed, 1, 10, props.state.keyboard_led.speed);
}

type ZoneKey = 'left' | 'mid' | 'right' | 'logo' | 'lightbar';

const draft = ref<KeyboardLedState>(cloneLedState(props.state.keyboard_led));
const activeZone = ref<ZoneKey>('left');
const profileName = ref('我的游戏灯效');
const dirty = ref(false);
const applying = ref(false);
const liveSaved = ref(true);
const applyFailed = ref(false);
let lastSynced = JSON.stringify(props.state.keyboard_led);
let debounceTimer: number | null = null;

emit('dirty-change', false);

watch(
  () => props.state.keyboard_led,
  (v) => {
    const nextJson = JSON.stringify(v);
    if (!dirty.value && nextJson !== lastSynced) {
      draft.value = cloneLedState(v);
      lastSynced = nextJson;
    }
  },
  { deep: true }
);

const isSingleZone = computed(() => props.state.capabilities.keyboard_type === 'wmi_single_zone');
const hasLogoLed = computed(() => props.state.capabilities.has_logo_led);
const hasLightbar = computed(() => props.state.capabilities.has_lightbar);

watch([isSingleZone, () => draft.value.zone_all_linked, hasLogoLed, hasLightbar], () => {
  if ((isSingleZone.value || draft.value.zone_all_linked) && (activeZone.value === 'mid' || activeZone.value === 'right')) {
    activeZone.value = 'left';
  }
  if (!hasLogoLed.value && activeZone.value === 'logo') {
    activeZone.value = 'left';
  }
  if (!hasLightbar.value && activeZone.value === 'lightbar') {
    activeZone.value = 'left';
  }
});

// 9 original palette swatches
const presets: RgbColor[] = [
  { r: 255, g: 0, b: 210 },
  { r: 162, g: 0, b: 255 },
  { r: 0, g: 0, b: 255 },
  { r: 0, g: 255, b: 229 },
  { r: 0, g: 255, b: 0 },
  { r: 255, g: 234, b: 0 },
  { r: 255, g: 144, b: 0 },
  { r: 255, g: 0, b: 0 },
  { r: 255, g: 255, b: 255 },
];

const allEffects = [
  { key: 'static', label: '静态常亮' },
  { key: 'breath', label: '呼吸模式' },
  { key: 'cycle', label: '七彩循环' },
  { key: 'wave', label: '波浪流光' },
  { key: 'dance', label: '动感舞蹈' },
  { key: 'tempo', label: '节奏律动' },
  { key: 'flash', label: '闪光脉冲' },
  { key: 'random', label: '随机闪烁' },
  { key: 'ripple', label: '涟漪波纹' },
  { key: 'scan', label: '光束扫描' },
  { key: 'snake', label: '贪吃蛇' },
  { key: 'reactive', label: '按键响应' },
];

const effects = computed(() =>
  props.state.capabilities.keyboard_type === 'hid_per_key_8910' ? allEffects : allEffects.slice(0, 8)
);

const kbdRows = [
  ['ESC', 'F1', 'F2', 'F3', 'F4', 'F5', 'F6', 'F7', 'F8', 'F9', 'F10', 'F11', 'F12', 'DEL'],
  ['`', '1', '2', '3', '4', '5', '6', '7', '8', '9', '0', '-', '=', 'BKSP'],
  ['TAB', 'Q', 'W', 'E', 'R', 'T', 'Y', 'U', 'I', 'O', 'P', '[', ']', '\\'],
  ['CAPS', 'A', 'S', 'D', 'F', 'G', 'H', 'J', 'K', 'L', ';', "'", 'ENTER'],
  ['LSHIFT', 'Z', 'X', 'C', 'V', 'B', 'N', 'M', ',', '.', '/', 'RSHIFT'],
  ['CTRL', 'FN', 'WIN', 'ALT', 'SPACE', 'ALT', 'CTRL', '←', '↑', '↓', '→'],
];

function rgbHex(c: RgbColor): string {
  return '#' + [c.r, c.g, c.b].map((x) => x.toString(16).padStart(2, '0')).join('');
}

function hexToRgb(hex: string): RgbColor {
  const h = hex.replace('#', '');
  return {
    r: parseInt(h.slice(0, 2), 16) || 0,
    g: parseInt(h.slice(2, 4), 16) || 0,
    b: parseInt(h.slice(4, 6), 16) || 0,
  };
}

const currentZoneColor = computed({
  get(): string {
    if (activeZone.value === 'lightbar') return rgbHex(draft.value.lightbar.color);
    return rgbHex(draft.value[activeZone.value]);
  },
  set(val: string) {
    const rgb = hexToRgb(val);
    if (activeZone.value === 'lightbar') {
      draft.value.lightbar.color = rgb;
    } else if ((isSingleZone.value || draft.value.zone_all_linked) && activeZone.value !== 'logo') {
      draft.value.left = cloneRgb(rgb);
      draft.value.mid = cloneRgb(rgb);
      draft.value.right = cloneRgb(rgb);
    } else {
      draft.value[activeZone.value] = rgb;
    }
    scheduleApplyLed();
  },
});

function pickPreset(c: RgbColor) {
  currentZoneColor.value = rgbHex(c);
}

const colorPickerOpen = ref(false);
const hexInput = ref(currentZoneColor.value.toUpperCase());

watch(
  currentZoneColor,
  (val) => {
    hexInput.value = val.toUpperCase();
  },
  { immediate: true }
);

const currentZoneRgb = computed<RgbColor>(() => {
  if (activeZone.value === 'lightbar') return draft.value.lightbar.color;
  return draft.value[activeZone.value];
});

function applyHexInput(commit = false) {
  const raw = hexInput.value.trim().replace(/^#/, '');
  if (/^[0-9a-fA-F]{6}$/.test(raw)) {
    const normalized = `#${raw.toUpperCase()}`;
    hexInput.value = normalized;
    if (normalized !== currentZoneColor.value.toUpperCase()) {
      currentZoneColor.value = normalized;
    }
  } else if (commit) {
    hexInput.value = currentZoneColor.value.toUpperCase();
  }
}

function setZoneChannel(ch: 'r' | 'g' | 'b', rawVal: unknown) {
  const cur = currentZoneRgb.value;
  const next: RgbColor = {
    r: cur.r,
    g: cur.g,
    b: cur.b,
    [ch]: clampInt(rawVal, 0, 255, cur[ch]),
  };
  currentZoneColor.value = rgbHex(next);
}

const ANIMATED_EFFECTS: readonly string[] = ['breath', 'cycle', 'wave', 'dance', 'tempo', 'flash', 'random'];
const AUTO_COLOR_EFFECTS: readonly string[] = ['cycle', 'wave', 'dance', 'random'];

const animPhase = ref(0);
let animTimer: number | null = null;
let animStart = performance.now();

const isAnimatedEffect = computed(
  () => draft.value.enabled && draft.value.brightness > 0 && ANIMATED_EFFECTS.includes(draft.value.effect)
);
const isAutoColorEffect = computed(() => AUTO_COLOR_EFFECTS.includes(draft.value.effect));

function stopAnim() {
  if (animTimer !== null) {
    window.clearInterval(animTimer);
    animTimer = null;
  }
}

watch(
  isAnimatedEffect,
  (on) => {
    stopAnim();
    if (on) {
      animStart = performance.now();
      animTimer = window.setInterval(() => {
        animPhase.value = (performance.now() - animStart) / 1000;
      }, 70);
    }
  },
  { immediate: true }
);

function hsvToRgb(hDeg: number, s: number, v: number): RgbColor {
  const h = (((hDeg % 360) + 360) % 360) / 60;
  const c = v * s;
  const x = c * (1 - Math.abs((h % 2) - 1));
  const sector = Math.floor(h);
  const table: [number, number, number][] = [
    [c, x, 0],
    [x, c, 0],
    [0, c, x],
    [0, x, c],
    [x, 0, c],
    [c, 0, x],
  ];
  const [r1, g1, b1] = table[sector % 6];
  const m = v - c;
  const to8 = (f: number) => Math.round(Math.min(1, Math.max(0, f + m)) * 255);
  return { r: to8(r1), g: to8(g1), b: to8(b1) };
}

function hashHue(seed: number): number {
  // Identical 32-bit algorithm to `hash_hue` in crates/colorful-ccd/src/backend/mod.rs
  let x = Math.imul(seed ^ 0x9e3779b9, 0x85ebca6b) >>> 0;
  x = (x ^ (x >>> 15)) >>> 0;
  x = Math.imul(x, 0x2c1b3c6d) >>> 0;
  x = (x ^ (x >>> 12)) >>> 0;
  return x % 360;
}

function scaleColor(c: RgbColor, k: number): RgbColor {
  const f = Math.min(1, Math.max(0, k));
  return { r: Math.round(c.r * f), g: Math.round(c.g * f), b: Math.round(c.b * f) };
}

function mixColor(a: RgbColor, b: RgbColor, t: number): RgbColor {
  const m = (x: number, y: number) => Math.round(x + (y - x) * t);
  return { r: m(a.r, b.r), g: m(a.g, b.g), b: m(a.b, b.b) };
}

// Mirrors the daemon's compute_led_effect_color so the on-screen keyboard matches the real one.
function effectColor(effect: string, base: RgbColor, t: number, speed: number): RgbColor {
  const sp = Math.min(10, Math.max(1, speed));
  const hueRate = 20 + sp * 10;
  const beatRate = 0.6 + sp * 0.3;
  const tau = Math.PI * 2;
  const frac = (x: number) => x - Math.floor(x);
  switch (effect) {
    case 'breath': {
      const period = Math.max(0.8, 4 - sp * 0.3);
      return scaleColor(base, 0.08 + 0.92 * (0.5 - 0.5 * Math.cos((tau * t) / period)));
    }
    case 'cycle':
      return hsvToRgb(t * hueRate, 1, 1);
    case 'wave':
      return hsvToRgb(t * hueRate, 1, 0.45 + 0.55 * (0.5 + 0.5 * Math.sin(tau * t * beatRate * 0.5)));
    case 'dance': {
      const beat = t * beatRate;
      const idx = Math.floor(beat);
      return hsvToRgb(hashHue(idx), 1, 0.55 + 0.45 * Math.pow(1 - (beat - idx), 1.5));
    }
    case 'tempo': {
      const p = frac(t * beatRate * 0.5);
      const pulse = (center: number, width: number) => Math.exp(-Math.pow((p - center) / width, 2));
      return scaleColor(base, Math.min(1, Math.max(0.12 + pulse(0.1, 0.06), 0.12 + 0.7 * pulse(0.3, 0.06))));
    }
    case 'flash':
      return scaleColor(base, frac(t * beatRate) < 0.2 ? 1 : 0.05);
    case 'random': {
      const step = t * beatRate * 0.8;
      const idx = Math.floor(step);
      return mixColor(hsvToRgb(hashHue(idx), 1, 1), hsvToRgb(hashHue(idx + 1), 1, 1), step - idx);
    }
    default:
      return base;
  }
}

function keyZoneGlow(colIdx: number, totalCols: number): string {
  if (!draft.value.enabled || draft.value.brightness === 0) return 'rgba(255,255,255,0.06)';
  const ratio = colIdx / Math.max(1, totalCols - 1);
  const zoneBase =
    isSingleZone.value || draft.value.zone_all_linked
      ? draft.value.left
      : ratio < 0.34
        ? draft.value.left
        : ratio < 0.67
          ? draft.value.mid
          : draft.value.right;
  // wave / dance / random get a per-column phase offset so the light visibly travels across the keys
  const spread = draft.value.effect === 'wave' || draft.value.effect === 'dance' || draft.value.effect === 'random';
  const t = isAnimatedEffect.value ? animPhase.value - (spread ? ratio * 1.2 : 0) : 0;
  const c = isAnimatedEffect.value ? effectColor(draft.value.effect, zoneBase, t, draft.value.speed) : zoneBase;
  const alpha = 0.25 + (draft.value.brightness / 4) * 0.65;
  return `rgba(${c.r}, ${c.g}, ${c.b}, ${alpha})`;
}

function scheduleApplyLed() {
  dirty.value = true;
  liveSaved.value = false;
  applyFailed.value = false;
  if (debounceTimer !== null) {
    window.clearTimeout(debounceTimer);
  }
  debounceTimer = window.setTimeout(() => {
    debounceTimer = null;
    void applyLed(true);
  }, 180);
}

async function applyLed(silent = false) {
  if (debounceTimer !== null) {
    window.clearTimeout(debounceTimer);
    debounceTimer = null;
  }
  applying.value = true;
  const sleepFallback = clampInt(props.state.keyboard_led.sleep_timer_secs, 15, 3600, 300);
  const safeState: KeyboardLedState = {
    ...cloneLedState(draft.value),
    brightness: clampInt(draft.value.brightness, 0, 4, props.state.keyboard_led.brightness),
    speed: clampInt(draft.value.speed, 1, 10, props.state.keyboard_led.speed),
    sleep_timer_secs: clampInt(draft.value.sleep_timer_secs, 15, 3600, sleepFallback),
  };
  const sent = JSON.stringify(safeState);
  try {
    const res = await ccApi.setKeyboardLed(safeState);
    if (res.ok) {
      dirty.value = false;
      liveSaved.value = true;
      applyFailed.value = false;
      lastSynced = sent;
    } else {
      applyFailed.value = true;
    }
    emit('status', res, { silentToast: silent && res.ok });
    emit('refresh');
  } catch (err: unknown) {
    applyFailed.value = true;
    emit('status', { ok: false, verified: false, message: formatError(err) });
  } finally {
    applying.value = false;
  }
}

function toggleEnabled() {
  draft.value.enabled = !draft.value.enabled;
  scheduleApplyLed();
}

function toggleZoneLinked() {
  draft.value.zone_all_linked = !draft.value.zone_all_linked;
  if (draft.value.zone_all_linked) {
    draft.value.mid = cloneRgb(draft.value.left);
    draft.value.right = cloneRgb(draft.value.left);
  }
  scheduleApplyLed();
}

function selectEffect(effectKey: string) {
  draft.value.effect = effectKey;
  scheduleApplyLed();
}

function toggleSleepTimer() {
  draft.value.sleep_timer_enabled = !draft.value.sleep_timer_enabled;
  if (!draft.value.sleep_timer_enabled) {
    clampSleepTimer();
  }
  scheduleApplyLed();
}

function toggleBootEffect() {
  draft.value.override_boot_effect = !draft.value.override_boot_effect;
  scheduleApplyLed();
}

async function saveProfile() {
  const name = profileName.value.trim();
  if (!name || applying.value) return;
  clampBrightnessAndSpeed();
  draft.value.saved_profiles.push({
    name,
    effect: draft.value.effect,
    brightness: draft.value.brightness,
    speed: draft.value.speed,
    direction: draft.value.direction,
    left: cloneRgb(draft.value.left),
    mid: cloneRgb(draft.value.mid),
    right: cloneRgb(draft.value.right),
    logo: cloneRgb(draft.value.logo),
    per_key_colors: clonePerKey(draft.value.per_key_colors),
  });
  await applyLed();
}

function loadProfile(idx: number) {
  const p = draft.value.saved_profiles[idx];
  if (!p || applying.value) return;
  draft.value.effect = p.effect;
  draft.value.brightness = p.brightness;
  draft.value.speed = p.speed;
  draft.value.direction = p.direction;
  draft.value.left = cloneRgb(p.left);
  draft.value.mid = cloneRgb(p.mid);
  draft.value.right = cloneRgb(p.right);
  draft.value.logo = cloneRgb(p.logo);
  void applyLed(true);
}

async function deleteProfile(idx: number) {
  if (applying.value) return;
  if (idx < 0 || idx >= draft.value.saved_profiles.length) return;
  draft.value.saved_profiles.splice(idx, 1);
  await applyLed();
}

const keyboardModeSummary = computed(() => {
  const t = props.state.capabilities.keyboard_type;
  if (t === 'wmi_single_zone') return '单区背光键盘';
  if (t === 'wmi_three_zone') return '三分区背光键盘';
  if (t === 'hid_per_key_8910') return '单键独立背光键盘';
  return '背光键盘';
});

onUnmounted(() => {
  stopAnim();
  if (debounceTimer !== null) {
    window.clearTimeout(debounceTimer);
  }
});
</script>

<template>
  <div class="stack">
    <!-- Live Keyboard Visual Preview -->
    <div class="card">
      <div class="card-header">
        <div>
          <div class="card-title">{{ hasLightbar ? '键盘与机身光条实时预览' : '键盘背光实时预览' }}</div>
          <div class="card-sub">{{ keyboardModeSummary }} · 开机与休眠唤醒自动恢复 · 调节后自动实时下发</div>
        </div>
        <div class="row">
          <span class="badge" :class="applying ? 'warn' : applyFailed ? 'danger' : liveSaved && !dirty ? 'ok' : 'accent'">
            {{ applying ? '同步中...' : applyFailed ? '下发失败' : liveSaved && !dirty ? '已实时生效' : '即将生效' }}
          </span>
          <span style="font-size: 12px; color: var(--text-secondary);">背光总开关</span>
          <div class="switch" :class="{ on: draft.enabled }" @click="toggleEnabled">
            <div class="switch-knob"></div>
          </div>
        </div>
      </div>

      <div class="kbd-board">
        <div v-for="(row, rIdx) in kbdRows" :key="rIdx" class="kbd-row">
          <div
            v-for="(k, cIdx) in row"
            :key="k + cIdx"
            class="keycap"
            :class="{
              'w-60': k === 'SPACE',
              'w-20': k === 'LSHIFT' || k === 'RSHIFT' || k === 'ENTER' || k === 'BKSP',
              'w-15': k === 'TAB' || k === 'CAPS',
            }"
            :style="{
              borderColor: keyZoneGlow(cIdx, row.length),
              boxShadow: draft.enabled && draft.brightness > 0 ? `inset 0 -2px 8px ${keyZoneGlow(cIdx, row.length)}` : 'none',
            }"
          >
            {{ k }}
          </div>
        </div>
      </div>
    </div>

    <div class="grid-2">
      <!-- Effect & Color Controls -->
      <div class="card stack">
        <div class="row-between">
          <div class="card-title">{{ isSingleZone ? '灯光效果与背光颜色' : '灯光效果与分区色彩' }}</div>
          <div v-if="!isSingleZone" class="row">
            <span class="card-sub">全键盘同步</span>
            <div class="switch" :class="{ on: draft.zone_all_linked }" @click="toggleZoneLinked">
              <div class="switch-knob"></div>
            </div>
          </div>
        </div>

        <div class="seg-group cols-4">
          <button
            v-for="ef in effects"
            :key="ef.key"
            class="seg-btn"
            :class="{ active: draft.effect === ef.key }"
            style="padding: 8px 10px;"
            @click="selectEffect(ef.key)"
          >
            <span class="seg-btn-title" style="font-size: 12px;">{{ ef.label }}</span>
          </button>
        </div>

        <!-- Zone selector -->
        <div class="row" style="margin-top: 4px;">
          <button class="btn sm" :class="{ primary: activeZone === 'left' }" @click="activeZone = 'left'">
            {{ isSingleZone || draft.zone_all_linked ? '键盘背光' : '左区' }}
          </button>
          <button v-if="!isSingleZone && !draft.zone_all_linked" class="btn sm" :class="{ primary: activeZone === 'mid' }" @click="activeZone = 'mid'">
            中区
          </button>
          <button v-if="!isSingleZone && !draft.zone_all_linked" class="btn sm" :class="{ primary: activeZone === 'right' }" @click="activeZone = 'right'">
            右区
          </button>
          <button v-if="hasLogoLed" class="btn sm" :class="{ primary: activeZone === 'logo' }" @click="activeZone = 'logo'">
            LOGO 灯
          </button>
          <button v-if="hasLightbar" class="btn sm" :class="{ primary: activeZone === 'lightbar' }" @click="activeZone = 'lightbar'">
            机身光条
          </button>
        </div>

        <div v-if="isAutoColorEffect" class="callout">
          当前为自动变色灯效，颜色由灯效自己决定；切回「静态常亮 / 呼吸 / 节奏律动 / 闪光脉冲」时才会使用下方自选颜色。
        </div>

        <!-- Custom dark color picker + 9 palette swatches -->
        <div class="row-between">
          <div class="row">
            <button
              type="button"
              class="dark-color-trigger"
              :aria-expanded="colorPickerOpen"
              @click="colorPickerOpen = !colorPickerOpen"
            >
              <span class="dark-color-swatch" :style="{ background: currentZoneColor }"></span>
              <span class="dark-color-hex">{{ currentZoneColor.toUpperCase() }}</span>
              <span class="dark-color-caret">{{ colorPickerOpen ? '收起' : '自定义' }}</span>
            </button>
          </div>
          <div class="row" style="gap: 6px;">
            <button
              v-for="(sw, idx) in presets"
              :key="idx"
              type="button"
              class="skin-dot"
              style="width: 22px; height: 22px;"
              :style="{ background: rgbHex(sw) }"
              @click="pickPreset(sw)"
            ></button>
          </div>
        </div>

        <div v-if="colorPickerOpen" class="dark-color-panel stack">
          <div class="row-between">
            <span class="card-sub">十六进制色值 (#RRGGBB)</span>
            <input
              type="text"
              v-model="hexInput"
              maxlength="7"
              spellcheck="false"
              placeholder="#00A8FF"
              class="dark-color-hex-input"
              @input="applyHexInput(false)"
              @blur="applyHexInput(true)"
              @keyup.enter="applyHexInput(true)"
            />
          </div>
          <div class="dark-color-rgb-row">
            <span class="badge" style="color: #f87171;">R</span>
            <input
              type="range"
              min="0"
              max="255"
              step="1"
              :value="currentZoneRgb.r"
              @input="setZoneChannel('r', ($event.target as HTMLInputElement).value)"
            />
            <span class="badge" style="min-width: 42px; justify-content: center;">{{ currentZoneRgb.r }}</span>
          </div>
          <div class="dark-color-rgb-row">
            <span class="badge" style="color: #4ade80;">G</span>
            <input
              type="range"
              min="0"
              max="255"
              step="1"
              :value="currentZoneRgb.g"
              @input="setZoneChannel('g', ($event.target as HTMLInputElement).value)"
            />
            <span class="badge" style="min-width: 42px; justify-content: center;">{{ currentZoneRgb.g }}</span>
          </div>
          <div class="dark-color-rgb-row">
            <span class="badge" style="color: #60a5fa;">B</span>
            <input
              type="range"
              min="0"
              max="255"
              step="1"
              :value="currentZoneRgb.b"
              @input="setZoneChannel('b', ($event.target as HTMLInputElement).value)"
            />
            <span class="badge" style="min-width: 42px; justify-content: center;">{{ currentZoneRgb.b }}</span>
          </div>
        </div>
      </div>

      <!-- Brightness, Speed, Sleep Timer, Boot Effect & Profiles -->
      <div class="card stack">
        <div class="card-title">亮度、速度、自动熄灯与常用预设</div>

        <div>
          <div class="row-between" style="margin-bottom: 6px;">
            <span>背光亮度（0–4 档）</span>
            <span class="badge accent">{{ draft.brightness }} / 4</span>
          </div>
          <input type="range" min="0" max="4" step="1" v-model.number="draft.brightness" @input="scheduleApplyLed" @change="clampBrightnessAndSpeed" />
        </div>

        <div v-if="draft.effect !== 'static'">
          <div class="row-between" style="margin-bottom: 6px;">
            <span>灯效动画速度</span>
            <span class="badge">{{ draft.speed }} / 10</span>
          </div>
          <input type="range" min="1" max="10" step="1" v-model.number="draft.speed" @input="scheduleApplyLed" @change="clampBrightnessAndSpeed" />
        </div>

        <div class="row-between">
          <div>
            <div style="font-weight: 600;">无操作自动熄灯</div>
            <div class="card-sub">长时间未按键时自动关闭背光以省电</div>
          </div>
          <div class="row">
            <input
              type="number"
              min="15"
              max="3600"
              v-model.number="draft.sleep_timer_secs"
              style="width: 78px;"
              :disabled="!draft.sleep_timer_enabled"
              @input="dirty = true; liveSaved = false"
              @change="onSleepTimerChange"
              @blur="onSleepTimerBlur"
            />
            <span class="card-sub">秒</span>
            <div class="switch" :class="{ on: draft.sleep_timer_enabled }" @click="toggleSleepTimer">
              <div class="switch-knob"></div>
            </div>
          </div>
        </div>

        <div class="row-between">
          <div>
            <div style="font-weight: 600;">开机阶段保持自定义灯效</div>
            <div class="card-sub">重启进入系统前优先沿用当前背光设置</div>
          </div>
          <div class="switch" :class="{ on: draft.override_boot_effect }" @click="toggleBootEffect">
            <div class="switch-knob"></div>
          </div>
        </div>

        <!-- Saved Profiles -->
        <div style="padding-top: 10px; border-top: 1px solid var(--border-hairline);">
          <div class="row" style="margin-bottom: 8px;">
            <input type="text" v-model="profileName" placeholder="输入预设名称" style="flex: 1;" />
            <button class="btn sm primary" :disabled="applying || !profileName.trim()" @click="saveProfile">
              {{ applying ? '保存中...' : '保存预设' }}
            </button>
          </div>
          <div v-if="draft.saved_profiles.length" class="row">
            <div v-for="(p, i) in draft.saved_profiles" :key="`${p.name}-${i}`" class="profile-chip">
              <button class="profile-chip-load" :disabled="applying" @click="loadProfile(i)">{{ p.name }}</button>
              <button class="profile-chip-del" :disabled="applying" title="删除预设" @click="deleteProfile(i)">×</button>
            </div>
          </div>
          <div v-else class="callout">
            暂无已保存灯效预设。调好左侧颜色与灯效后，输入名称点击「保存预设」即可随时一键切换。
          </div>
        </div>
      </div>
    </div>

    <details class="tech-fold">
      <summary>查看底层硬件详情</summary>
      <div class="tech-fold-body">
        <div>键盘灯控类型：<code>{{ state.capabilities.keyboard_type }}</code> · LOGO 灯：<code>{{ state.capabilities.has_logo_led ? '支持' : '无' }}</code> · 光条：<code>{{ state.capabilities.has_lightbar ? '支持' : '无' }}</code></div>
        <div>通道协议：WMI 0x67 单区/三区背光 · ITE 8910 逐键 RGB (048D:8910) · ITE 8297 光条 (048D:8297) · EC CMD 121 Sub 24/30</div>
      </div>
    </details>
  </div>
</template>

<style scoped>
.dark-color-trigger {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  padding: 5px 10px;
  border-radius: var(--radius-sm);
  border: 1px solid var(--border-strong);
  background: var(--bg-surface-2);
  color: var(--text-primary);
  cursor: pointer;
  transition: border-color 0.14s ease, background 0.14s ease;
}

.dark-color-trigger:hover {
  border-color: var(--accent);
  background: var(--bg-elevated);
}

.dark-color-swatch {
  width: 20px;
  height: 20px;
  border-radius: 4px;
  border: 1px solid rgba(255, 255, 255, 0.25);
  flex-shrink: 0;
}

.dark-color-hex {
  font-family: var(--font-mono);
  font-size: 12px;
  font-weight: 600;
}

.dark-color-caret {
  font-size: 11px;
  color: var(--text-secondary);
}

.dark-color-panel {
  gap: 10px;
  padding: 12px;
  border-radius: var(--radius-sm);
  border: 1px solid var(--border-strong);
  background: var(--bg-surface-2);
}

.dark-color-hex-input {
  width: 110px;
  font-family: var(--font-mono);
  text-transform: uppercase;
}

.dark-color-rgb-row {
  display: grid;
  grid-template-columns: 30px 1fr 44px;
  align-items: center;
  gap: 10px;
}

.profile-chip {
  display: inline-flex;
  align-items: center;
  border-radius: var(--radius-sm);
  border: 1px solid var(--border-strong);
  background: var(--bg-surface-2);
  overflow: hidden;
}

.profile-chip-load {
  border: none;
  background: transparent;
  color: var(--text-primary);
  font-size: 11.5px;
  font-weight: 600;
  padding: 5px 9px;
  cursor: pointer;
}

.profile-chip-load:hover:not(:disabled) {
  background: var(--bg-elevated);
}

.profile-chip-del {
  border: none;
  border-left: 1px solid var(--border-hairline);
  background: transparent;
  color: var(--text-secondary);
  font-size: 13px;
  line-height: 1;
  padding: 5px 8px;
  cursor: pointer;
}

.profile-chip-del:hover:not(:disabled) {
  background: var(--danger-soft);
  color: #fca5a5;
}

.tech-fold {
  border: 1px solid var(--border-hairline);
  border-radius: var(--radius-md);
  background: var(--bg-surface);
  padding: 10px 14px;
}

.tech-fold summary {
  cursor: pointer;
  font-size: 12px;
  font-weight: 600;
  color: var(--text-secondary);
}

.tech-fold-body {
  margin-top: 8px;
  display: flex;
  flex-direction: column;
  gap: 4px;
  font-size: 12px;
  color: var(--text-muted);
  font-family: var(--font-mono);
}
</style>
