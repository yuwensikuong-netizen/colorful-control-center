<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import type {
  FlexikeyProfile,
  FlexikeyState,
  FullControlCenterState,
  KeyAction,
  KeyBinding,
  OsdEvent,
  WriteVerifyResult,
} from '../api/ipc';
import { ccApi, clampInt, formatError } from '../api/ipc';
import DarkSelect from '../components/DarkSelect.vue';
import type { DarkSelectGroup, DarkSelectOption } from '../components/DarkSelect.vue';

const props = defineProps<{ state: FullControlCenterState }>();
const emit = defineEmits<{
  (e: 'status', res: WriteVerifyResult): void;
  (e: 'osd', ev: OsdEvent): void;
  (e: 'refresh'): void;
  (e: 'dirty-change', dirty: boolean): void;
}>();

function cloneAction(action: KeyAction): KeyAction {
  switch (action.kind) {
    case 'remap_key':
      return { kind: 'remap_key', target_key: action.target_key };
    case 'text_macro':
      return { kind: 'text_macro', text: action.text };
    case 'recorded_macro':
      return {
        kind: 'recorded_macro',
        enable_delay: action.enable_delay,
        steps: action.steps.map((s) => ({ key: s.key, is_press: s.is_press, delay_ms: s.delay_ms })),
      };
    case 'launch_app':
      return { kind: 'launch_app', command: action.command };
    case 'disable':
      return { kind: 'disable' };
    default: {
      const _exhaustive: never = action;
      return _exhaustive;
    }
  }
}

function cloneBinding(b: KeyBinding): KeyBinding {
  return {
    trigger_key: b.trigger_key,
    is_mouse: b.is_mouse,
    action: cloneAction(b.action),
  };
}

function cloneProfile(p: FlexikeyProfile): FlexikeyProfile {
  return {
    name: p.name,
    bindings: p.bindings.map(cloneBinding),
  };
}

function cloneFlexikeyState(s: FlexikeyState): FlexikeyState {
  const heatmapCopy: Record<string, number> = {};
  for (const k of Object.keys(s.heatmap)) {
    heatmapCopy[k] = s.heatmap[k];
  }
  return {
    enabled: s.enabled,
    keyboard_hook_active: s.keyboard_hook_active,
    mouse_hook_active: s.mouse_hook_active,
    active_profile_idx: s.active_profile_idx,
    profiles: s.profiles.map(cloneProfile),
    heatmap_enabled: s.heatmap_enabled,
    heatmap: heatmapCopy,
    emergency_chord: s.emergency_chord,
  };
}

function formatActionLabel(action: KeyAction): string {
  switch (action.kind) {
    case 'text_macro':
      return `自动输入：「${action.text}」`;
    case 'remap_key':
      return `改键为：${action.target_key}`;
    case 'launch_app':
      return `启动程序：${action.command}`;
    case 'disable':
      return '禁用按键';
    case 'recorded_macro':
      return `录制宏（${action.steps.length} 步）`;
    default: {
      const _exhaustive: never = action;
      return String(_exhaustive);
    }
  }
}

const activeSection = ref<'fn_osd' | 'flexikey'>('fn_osd');
emit('dirty-change', false);

// ==================== Section 1: Fn OSD ====================
const osdEnabled = ref(props.state.fn_osd.osd_enabled);
const osdDuration = ref(props.state.fn_osd.osd_duration_ms);
const osdPos = ref(props.state.fn_osd.osd_position);
const osdBusy = ref(false);
const testingEventId = ref<number | null>(null);

watch(
  () => props.state.fn_osd,
  (v) => {
    if (!osdBusy.value) {
      osdEnabled.value = v.osd_enabled;
      osdDuration.value = v.osd_duration_ms;
      osdPos.value = v.osd_position;
    }
  },
  { deep: true }
);

const fnShortcuts = [
  { combo: 'Fn + F1', desc: '开关触控板', eventId: 252 },
  { combo: 'Fn + F4 / F5', desc: '键盘背光亮度降低 / 升高', eventId: 130 },
  { combo: 'Fn + /', desc: '切换键盘背光颜色', eventId: 57 },
  { combo: 'Fn + *', desc: '键盘背光总开关', eventId: 159 },
  { combo: 'Fn + 1', desc: '风扇最大转速强冷', eventId: 143 },
  { combo: 'Fn + 3', desc: '切换电源性能模式', eventId: 112 },
  { combo: 'Fn + F10', desc: '摄像头硬件开关', eventId: 246 },
  { combo: 'Fn + F11', desc: '飞行模式（无线网络总开关）', eventId: 133 },
  { combo: 'Fn + Backspace', desc: '启停改键与宏引擎', eventId: 123 },
  { combo: 'Fn + Esc', desc: '呼出七彩虹控制中心', eventId: 149 },
];

async function saveOsdSettings() {
  osdBusy.value = true;
  osdDuration.value = clampInt(osdDuration.value, 800, 4500, props.state.fn_osd.osd_duration_ms);
  try {
    await ccApi.setFnOsdConfig(osdEnabled.value, osdDuration.value, osdPos.value);
    emit('status', { ok: true, verified: true, message: 'Fn 快捷键与屏幕提示设置已生效' });
    emit('refresh');
  } catch (err: unknown) {
    emit('status', { ok: false, verified: false, message: formatError(err) });
  } finally {
    osdBusy.value = false;
  }
}

async function testHotkey(eventId: number) {
  if (testingEventId.value !== null) return;
  testingEventId.value = eventId;
  try {
    const ev = await ccApi.triggerTestFnEvent(eventId);
    emit('osd', ev);
    emit('status', { ok: true, verified: true, message: `已预览快捷键提示：${ev.title}` });
    emit('refresh');
  } catch (err: unknown) {
    emit('status', { ok: false, verified: false, message: formatError(err) });
  } finally {
    testingEventId.value = null;
  }
}

// ==================== Section 2: Flexikey Macro & Remap ====================
const draft = ref<FlexikeyState>(cloneFlexikeyState(props.state.flexikey));
const selectedKey = ref('F1');
type ActionKindKey = 'remap_key' | 'text_macro' | 'launch_app' | 'disable';
const actionKind = ref<ActionKindKey>('text_macro');

const ACTION_KIND_OPTIONS: readonly DarkSelectOption<ActionKindKey>[] = [
  { value: 'text_macro', label: '自动输入文本短语' },
  { value: 'remap_key', label: '单键改键映射' },
  { value: 'launch_app', label: '启动应用 / 命令' },
  { value: 'disable', label: '禁用此按键' },
];

const OSD_POS_OPTIONS: readonly DarkSelectOption<string>[] = [
  { value: 'bottom_center', label: '底部居中（推荐）' },
  { value: 'top_right', label: '右上角' },
  { value: 'center', label: '屏幕正中' },
];

const profileOptions = computed<readonly DarkSelectOption<number>[]>(() =>
  draft.value.profiles.map((p, i) => ({ value: i, label: `${i + 1}. ${p.name} (${p.bindings.length})` }))
);
const targetKey = ref('ENTER');
const textMacro = ref('gg wp');
const launchCmd = ref('firefox');
const newProfileName = ref('');
const showHeatmap = ref(false);
const flexiBusy = ref(false);
let lastSyncedFlexikey = JSON.stringify(props.state.flexikey);

watch(
  () => props.state.flexikey,
  (v) => {
    const nextJson = JSON.stringify(v);
    if (!flexiBusy.value && nextJson !== lastSyncedFlexikey) {
      draft.value = cloneFlexikeyState(v);
      lastSyncedFlexikey = nextJson;
    }
  },
  { deep: true }
);

const activeProfile = computed(
  () => draft.value.profiles[draft.value.active_profile_idx] || draft.value.profiles[0]
);

const keyRows = [
  ['ESC', 'F1', 'F2', 'F3', 'F4', 'F5', 'F6', 'F7', 'F8', 'F9', 'F10', 'F11', 'F12'],
  ['1', '2', '3', '4', '5', '6', '7', '8', '9', '0', 'BACKSPACE'],
  ['TAB', 'Q', 'W', 'E', 'R', 'T', 'Y', 'U', 'I', 'O', 'P'],
  ['CAPS', 'A', 'S', 'D', 'F', 'G', 'H', 'J', 'K', 'L', 'ENTER'],
  ['LSHIFT', 'Z', 'X', 'C', 'V', 'B', 'N', 'M', 'SPACE'],
];

const targetKeyGroups: { group: string; keys: { value: string; label: string }[] }[] = [
  {
    group: '常用控制键',
    keys: [
      { value: 'ENTER', label: 'ENTER (回车)' },
      { value: 'SPACE', label: 'SPACE (空格)' },
      { value: 'ESC', label: 'ESC (退出)' },
      { value: 'TAB', label: 'TAB (制表)' },
      { value: 'BACKSPACE', label: 'BACKSPACE (退格)' },
      { value: 'CAPS', label: 'CAPS (大写锁定)' },
      { value: 'LSHIFT', label: 'LSHIFT (左 Shift)' },
      { value: 'RSHIFT', label: 'RSHIFT (右 Shift)' },
      { value: 'LCTRL', label: 'LCTRL (左 Ctrl)' },
      { value: 'LALT', label: 'LALT (左 Alt)' },
      { value: 'LWIN', label: 'LWIN (系统键)' },
      { value: 'UP', label: 'UP (方向上)' },
      { value: 'DOWN', label: 'DOWN (方向下)' },
      { value: 'LEFT', label: 'LEFT (方向左)' },
      { value: 'RIGHT', label: 'RIGHT (方向右)' },
    ],
  },
  {
    group: '功能键 F1 – F12',
    keys: ['F1', 'F2', 'F3', 'F4', 'F5', 'F6', 'F7', 'F8', 'F9', 'F10', 'F11', 'F12'].map((k) => ({
      value: k,
      label: k,
    })),
  },
  {
    group: '字母键 A – Z',
    keys: 'ABCDEFGHIJKLMNOPQRSTUVWXYZ'.split('').map((k) => ({ value: k, label: k })),
  },
  {
    group: '数字键 0 – 9',
    keys: '1234567890'.split('').map((k) => ({ value: k, label: k })),
  },
  {
    group: '鼠标按键',
    keys: [
      { value: 'BTN_LEFT', label: '鼠标左键 (BTN_LEFT)' },
      { value: 'BTN_RIGHT', label: '鼠标右键 (BTN_RIGHT)' },
      { value: 'BTN_MIDDLE', label: '鼠标中键 (BTN_MIDDLE)' },
      { value: 'BTN_SIDE', label: '鼠标侧键 1 (BTN_SIDE)' },
      { value: 'BTN_EXTRA', label: '鼠标侧键 2 (BTN_EXTRA)' },
    ],
  },
];

const targetKeyDarkGroups: readonly DarkSelectGroup<string>[] = targetKeyGroups.map((g) => ({
  group: g.group,
  options: g.keys,
}));

const maxHeat = computed(() => {
  const vals = Object.values(draft.value.heatmap);
  return Math.max(1, ...vals);
});

function heatBg(k: string): string | undefined {
  if (!showHeatmap.value) return undefined;
  const count = draft.value.heatmap[k] || 0;
  if (count === 0) return '#151a22';
  const ratio = Math.min(1, count / maxHeat.value);
  const r = Math.round(20 + ratio * 225);
  const g = Math.round(160 * (1 - ratio * 0.7));
  const b = Math.round(255 * (1 - ratio));
  return `rgba(${r}, ${g}, ${b}, 0.42)`;
}

function hasBinding(k: string): boolean {
  return activeProfile.value?.bindings.some((b) => b.trigger_key === k) ?? false;
}

function syncEditorFromKey(k: string) {
  const existing = activeProfile.value?.bindings.find((b) => b.trigger_key === k);
  if (!existing) return;
  switch (existing.action.kind) {
    case 'remap_key':
      actionKind.value = 'remap_key';
      targetKey.value = existing.action.target_key;
      break;
    case 'text_macro':
      actionKind.value = 'text_macro';
      textMacro.value = existing.action.text;
      break;
    case 'launch_app':
      actionKind.value = 'launch_app';
      launchCmd.value = existing.action.command;
      break;
    case 'disable':
      actionKind.value = 'disable';
      break;
    case 'recorded_macro':
      break;
  }
}

async function persistFlexikey() {
  flexiBusy.value = true;
  try {
    const res = await ccApi.setFlexikeyState(draft.value);
    if (res.ok) {
      lastSyncedFlexikey = JSON.stringify(draft.value);
    }
    emit('status', res);
    emit('refresh');
  } catch (err: unknown) {
    emit('status', { ok: false, verified: false, message: formatError(err) });
  } finally {
    flexiBusy.value = false;
  }
}

function addOrUpdateBinding() {
  if (!activeProfile.value || flexiBusy.value) return;
  let action: KeyAction;
  if (actionKind.value === 'remap_key') {
    action = { kind: 'remap_key', target_key: targetKey.value };
  } else if (actionKind.value === 'text_macro') {
    if (!textMacro.value.trim()) {
      emit('status', { ok: false, verified: false, message: '请输入需要自动输入的文本内容' });
      return;
    }
    action = { kind: 'text_macro', text: textMacro.value };
  } else if (actionKind.value === 'launch_app') {
    if (!launchCmd.value.trim()) {
      emit('status', { ok: false, verified: false, message: '请输入需要启动的程序或命令' });
      return;
    }
    action = { kind: 'launch_app', command: launchCmd.value.trim() };
  } else {
    action = { kind: 'disable' };
  }

  const idx = activeProfile.value.bindings.findIndex((b) => b.trigger_key === selectedKey.value);
  const entry: KeyBinding = {
    trigger_key: selectedKey.value,
    is_mouse: selectedKey.value.startsWith('BTN_'),
    action,
  };
  if (idx >= 0) activeProfile.value.bindings[idx] = entry;
  else activeProfile.value.bindings.push(entry);
  void persistFlexikey();
}

function removeBinding(k: string) {
  if (!activeProfile.value || flexiBusy.value) return;
  activeProfile.value.bindings = activeProfile.value.bindings.filter((b) => b.trigger_key !== k);
  void persistFlexikey();
}

function addProfile() {
  if (flexiBusy.value) return;
  if (draft.value.profiles.length >= 12) {
    emit('status', { ok: false, verified: false, message: '最多支持 12 套配置方案' });
    return;
  }
  const name = newProfileName.value.trim() || `方案 ${draft.value.profiles.length + 1}`;
  draft.value.profiles.push({ name, bindings: [] });
  draft.value.active_profile_idx = draft.value.profiles.length - 1;
  newProfileName.value = '';
  void persistFlexikey();
}

function deleteProfile() {
  if (flexiBusy.value || draft.value.profiles.length <= 1) return;
  draft.value.profiles.splice(draft.value.active_profile_idx, 1);
  draft.value.active_profile_idx = 0;
  void persistFlexikey();
}

async function clickKey(k: string) {
  selectedKey.value = k;
  syncEditorFromKey(k);
  if (showHeatmap.value) {
    try {
      await ccApi.simulateFlexikeyHit(k);
      emit('refresh');
    } catch (err: unknown) {
      emit('status', { ok: false, verified: false, message: formatError(err) });
    }
  }
}

function selectMouseKey(mb: string) {
  selectedKey.value = mb;
  syncEditorFromKey(mb);
}

async function resetHeatmap() {
  try {
    await ccApi.clearFlexikeyHeatmap();
    emit('status', { ok: true, verified: true, message: '按键热力图统计已清零' });
    emit('refresh');
  } catch (err: unknown) {
    emit('status', { ok: false, verified: false, message: formatError(err) });
  }
}
</script>

<template>
  <div class="stack">
    <!-- Top Section Segmented Switch -->
    <div class="seg-group cols-2">
      <button class="seg-btn" :class="{ active: activeSection === 'fn_osd' }" @click="activeSection = 'fn_osd'">
        <span class="seg-btn-title">Fn 提示</span>
        <span class="seg-btn-desc">屏幕浮层提示与原厂快捷键测试</span>
      </button>
      <button class="seg-btn" :class="{ active: activeSection === 'flexikey' }" @click="activeSection = 'flexikey'">
        <span class="seg-btn-title">改键与宏</span>
        <span class="seg-btn-desc">单键重映射、文本短语宏与按键热力图</span>
      </button>
    </div>

    <!-- ==================== Section 1: Fn 提示 ==================== -->
    <template v-if="activeSection === 'fn_osd'">
      <div class="grid-2">
        <!-- OSD Preferences -->
        <div class="card stack">
          <div class="card-header">
            <div>
              <div class="card-title">Fn 屏幕提示设置</div>
              <div class="card-sub">按下 Fn 组合键时显示屏幕提示浮层 · 修改后立即生效</div>
            </div>
            <span class="badge ok">即时生效</span>
          </div>

          <div class="row-between">
            <div>
              <div style="font-weight: 600;">启用屏幕提示浮层</div>
              <div class="card-sub">窗口收起至托盘时自动转为系统桌面通知</div>
            </div>
            <div class="switch" :class="{ on: osdEnabled }" @click="osdEnabled = !osdEnabled; saveOsdSettings()">
              <div class="switch-knob"></div>
            </div>
          </div>

          <div>
            <div class="row-between" style="margin-bottom: 6px;">
              <span>提示停留时长</span>
              <span class="badge">{{ osdDuration }} 毫秒</span>
            </div>
            <input type="range" min="800" max="4500" step="200" v-model.number="osdDuration" @change="saveOsdSettings" />
          </div>

          <div class="row-between">
            <span style="font-weight: 600;">提示显示位置</span>
            <DarkSelect v-model="osdPos" :options="OSD_POS_OPTIONS" @change="saveOsdSettings" />
          </div>
        </div>

        <!-- Recent Hardware Event Log -->
        <div class="card stack">
          <div class="card-header">
            <div>
              <div class="card-title">近期快捷键触发记录</div>
              <div class="card-sub">记录最近按下的硬件快捷键与测试预览事件</div>
            </div>
            <span class="badge">{{ state.fn_osd.recent_events.length }} 条</span>
          </div>

          <div v-if="state.fn_osd.recent_events.length === 0" class="callout">
            暂无快捷键触发记录。你可以点击下方快捷键列表中的「测试 OSD」按钮预览提示效果。
          </div>
          <div v-else class="stack" style="gap: 6px; max-height: 175px; overflow-y: auto;">
            <div
              v-for="(ev, idx) in state.fn_osd.recent_events"
              :key="idx"
              class="row-between event-item"
            >
              <div>
                <strong style="font-size: 12.5px;">{{ ev.title }}</strong>
                <span class="card-sub" style="margin-left: 8px;">{{ ev.subtitle }}</span>
              </div>
              <span class="badge">{{ ev.value_pct !== undefined && ev.value_pct !== null ? `${ev.value_pct}%` : '已触发' }}</span>
            </div>
          </div>
        </div>
      </div>

      <!-- Fn Hotkey Matrix -->
      <div class="card">
        <div class="card-header">
          <div>
            <div class="card-title">Fn 快捷键说明与 OSD 预览</div>
            <div class="card-sub">点击右侧按钮可现场模拟并查看屏幕提示效果</div>
          </div>
        </div>

        <div class="grid-2" style="gap: 10px;">
          <div v-for="item in fnShortcuts" :key="item.combo" class="row-between shortcut-item">
            <div>
              <span class="badge accent" style="margin-right: 8px;">{{ item.combo }}</span>
              <span style="font-size: 12.5px;">{{ item.desc }}</span>
            </div>
            <button class="btn sm" :disabled="testingEventId !== null" @click="testHotkey(item.eventId)">
              {{ testingEventId === item.eventId ? '触发中...' : '测试 OSD' }}
            </button>
          </div>
        </div>
      </div>
    </template>

    <!-- ==================== Section 2: 改键与宏 ==================== -->
    <template v-else>
      <!-- Header Bar -->
      <div class="card row-between">
        <div>
          <div class="card-title">键盘改键、短语宏与按键热力图</div>
          <div class="card-sub">支持最多 12 套方案 · 紧急解除全部改键：<code>{{ draft.emergency_chord }}</code></div>
        </div>
        <div class="row">
          <button class="btn sm" :class="{ primary: showHeatmap }" @click="showHeatmap = !showHeatmap">
            {{ showHeatmap ? '切回改键模式' : '查看按键热力图' }}
          </button>
          <span style="font-size: 12px;">总开关 (Fn+Backspace)</span>
          <div class="switch" :class="{ on: draft.enabled }" @click="draft.enabled = !draft.enabled; persistFlexikey()">
            <div class="switch-knob"></div>
          </div>
        </div>
      </div>

      <!-- Visual Keyboard Selector / Heatmap -->
      <div class="card">
        <div class="card-header">
          <div class="row">
            <span class="card-title">
              {{ showHeatmap ? '按键频次热力图（点击按键可测试计数）' : '选择要改键或绑定宏的按键' }}
            </span>
            <span class="badge accent">当前选中：{{ selectedKey }}</span>
          </div>
          <div class="row">
            <DarkSelect v-model="draft.active_profile_idx" :options="profileOptions" :disabled="flexiBusy" @change="persistFlexikey" />
            <input type="text" v-model="newProfileName" placeholder="新建方案名" style="width: 120px;" />
            <button class="btn sm" :disabled="flexiBusy" @click="addProfile">+ 新建</button>
            <button class="btn sm danger" :disabled="flexiBusy || draft.profiles.length <= 1" @click="deleteProfile">删除</button>
            <button v-if="showHeatmap" class="btn sm" @click="resetHeatmap">清零热图</button>
          </div>
        </div>

        <div class="kbd-board">
          <div v-for="(row, rIdx) in keyRows" :key="rIdx" class="kbd-row">
            <div
              v-for="k in row"
              :key="k"
              class="keycap"
              :class="{
                selected: selectedKey === k,
                'w-60': k === 'SPACE',
                'w-20': k === 'LSHIFT' || k === 'ENTER' || k === 'BACKSPACE',
              }"
              :style="{
                background: heatBg(k),
                borderColor: hasBinding(k) ? 'var(--accent)' : undefined,
              }"
              @click="clickKey(k)"
            >
              <span>{{ k }}</span>
              <span v-if="showHeatmap && draft.heatmap[k]" style="font-size: 9px; color: #fde68a;">{{ draft.heatmap[k] }}</span>
              <span v-else-if="hasBinding(k)" style="font-size: 8.5px; color: var(--accent);">已绑定</span>
            </div>
          </div>
        </div>

        <!-- Mouse side buttons -->
        <div class="row" style="margin-top: 10px;">
          <span class="card-sub">鼠标扩展键：</span>
          <button
            v-for="mb in ['BTN_SIDE', 'BTN_EXTRA', 'BTN_MIDDLE']"
            :key="mb"
            class="btn sm"
            :class="{ primary: selectedKey === mb }"
            @click="selectMouseKey(mb)"
          >
            {{ mb === 'BTN_SIDE' ? '侧键 1 (BTN_SIDE)' : mb === 'BTN_EXTRA' ? '侧键 2 (BTN_EXTRA)' : '中键 (BTN_MIDDLE)' }}
          </button>
        </div>
      </div>

      <!-- Binding Editor + Current Profile List -->
      <div class="grid-2">
        <div class="card stack">
          <div class="card-title">设置按键 [{{ selectedKey }}] 的动作</div>

          <div class="row">
            <DarkSelect v-model="actionKind" :options="ACTION_KIND_OPTIONS" style="flex: 1;" />
          </div>

          <div v-if="actionKind === 'text_macro'">
            <div class="card-sub" style="margin-bottom: 4px;">按下后自动键入的文本：</div>
            <input type="text" v-model="textMacro" style="width: 100%;" placeholder="例如：gg wp / 常用回复" />
          </div>
          <div v-else-if="actionKind === 'remap_key'">
            <div class="card-sub" style="margin-bottom: 4px;">选择映射目标键：</div>
            <DarkSelect v-model="targetKey" :groups="targetKeyDarkGroups" style="width: 100%;" />
          </div>
          <div v-else-if="actionKind === 'launch_app'">
            <div class="card-sub" style="margin-bottom: 4px;">要启动的程序或命令：</div>
            <input type="text" v-model="launchCmd" style="width: 100%;" placeholder="例如：firefox / gnome-terminal" />
          </div>
          <div v-else class="callout">
            启用后，按下 <strong>{{ selectedKey }}</strong> 将不产生任何输入，适合防止游戏中误触。
          </div>

          <div class="row-between">
            <button v-if="hasBinding(selectedKey)" class="btn danger sm" :disabled="flexiBusy" @click="removeBinding(selectedKey)">
              移除绑定
            </button>
            <span v-else class="card-sub">尚未给 {{ selectedKey }} 绑定规则</span>
            <button class="btn primary" :disabled="flexiBusy" @click="addOrUpdateBinding">
              {{ flexiBusy ? '保存中...' : '保存并生效' }}
            </button>
          </div>
        </div>

        <div class="card stack">
          <div class="card-title">当前方案已绑定规则 ({{ activeProfile?.bindings.length || 0 }})</div>
          <div v-if="!activeProfile || activeProfile.bindings.length === 0" class="callout">
            当前方案暂无任何改键或宏规则。请在上方键盘图点选任意按键，然后在左侧选择动作并点击「保存并生效」。
          </div>
          <div v-else class="stack" style="gap: 7px; max-height: 200px; overflow-y: auto;">
            <div v-for="b in activeProfile.bindings" :key="b.trigger_key" class="row-between rule-item">
              <div>
                <span class="badge accent" style="margin-right: 8px;">{{ b.trigger_key }}</span>
                <span style="font-size: 12.5px;">{{ formatActionLabel(b.action) }}</span>
              </div>
              <button class="btn sm danger" :disabled="flexiBusy" @click="removeBinding(b.trigger_key)">删除</button>
            </div>
          </div>
        </div>
      </div>
    </template>

    <details class="tech-fold">
      <summary>查看底层硬件详情</summary>
      <div class="tech-fold-body">
        <div>Fn OSD 监听：WMI 事件 (ABBC0F6B) / /dev/colorful_clevo 中断队列 · 桌面降级：notify-send</div>
        <div>Flexikey 引擎：Linux 内核 evdev + /dev/uinput（兼容 Wayland 与 X11）· 紧急解锁：{{ draft.emergency_chord }}</div>
      </div>
    </details>
  </div>
</template>

<style scoped>
.event-item {
  padding: 6px 10px;
  background: var(--bg-surface-2);
  border-radius: 6px;
}

.shortcut-item {
  padding: 10px 12px;
  background: var(--bg-surface-2);
  border: 1px solid var(--border-hairline);
  border-radius: 7px;
}

.rule-item {
  padding: 8px 10px;
  background: var(--bg-surface-2);
  border-radius: 6px;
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
