<script setup lang="ts">
import { computed, onUnmounted, ref, watch } from 'vue';
import type {
  AntiDustConfig,
  FanCurve4,
  FanCurveSet,
  FullControlCenterState,
  WriteVerifyResult,
} from '../api/ipc';
import { ccApi, clampInt, FAN_MODE_LABELS, formatError } from '../api/ipc';
import UnsavedBar from '../components/UnsavedBar.vue';

const props = defineProps<{ state: FullControlCenterState }>();
const emit = defineEmits<{
  (e: 'status', res: WriteVerifyResult): void;
  (e: 'refresh'): void;
  (e: 'dirty-change', dirty: boolean): void;
}>();

type FanChannel = 'cpu' | 'gpu1' | 'gpu2';
type DragNode = 'n2' | 'n3';

interface FanModeOption {
  id: number;
  key: FullControlCenterState['fan']['mode'];
  title: string;
  sub: string;
}

interface CurveTemplate {
  id: 'silent' | 'balanced' | 'aggressive';
  label: string;
  t2: number;
  d2: number;
  t3: number;
  d3: number;
}

function cloneCurve(c: FanCurve4): FanCurve4 {
  return {
    t1: c.t1, d1: c.d1,
    t2: c.t2, d2: c.d2,
    t3: c.t3, d3: c.d3,
    t4: c.t4, d4: c.d4,
  };
}

function cloneCurveSet(src: FanCurveSet): FanCurveSet {
  return {
    cpu: cloneCurve(src.cpu),
    gpu1: cloneCurve(src.gpu1),
    gpu2: cloneCurve(src.gpu2),
  };
}

function curvesEqual(a: FanCurve4, b: FanCurve4): boolean {
  return (
    a.t1 === b.t1 && a.d1 === b.d1 &&
    a.t2 === b.t2 && a.d2 === b.d2 &&
    a.t3 === b.t3 && a.d3 === b.d3 &&
    a.t4 === b.t4 && a.d4 === b.d4
  );
}

function cloneAntiDust(cfg: AntiDustConfig): AntiDustConfig {
  return { ...cfg };
}

function antiDustEditableEqual(a: AntiDustConfig, b: AntiDustConfig): boolean {
  return a.run_on_resume === b.run_on_resume && a.day_mask === b.day_mask && a.hour === b.hour;
}

const selectedChannel = ref<FanChannel>('cpu');
const draftCurves = ref<FanCurveSet>(cloneCurveSet(props.state.fan.curves));
const draftOffset = ref<number>(props.state.fan.offset_pct);
const draftAntiDust = ref<AntiDustConfig>(cloneAntiDust(props.state.fan.antidust));
const lastSyncedAntiDust = ref<AntiDustConfig>(cloneAntiDust(props.state.fan.antidust));

const isAntiDustDirty = computed(
  () => !antiDustEditableEqual(draftAntiDust.value, lastSyncedAntiDust.value),
);

const modeBusy = ref(false);
const savingCurve = ref(false);
const offsetDragging = ref(false);
const offsetSaving = ref(false);
const antidustBusy = ref(false);
const scheduleSaving = ref(false);

const svgRef = ref<SVGSVGElement | null>(null);
const draggingNode = ref<DragNode | null>(null);

const isCurveDirty = computed(
  () =>
    !curvesEqual(draftCurves.value.cpu, props.state.fan.curves.cpu) ||
    !curvesEqual(draftCurves.value.gpu1, props.state.fan.curves.gpu1) ||
    !curvesEqual(draftCurves.value.gpu2, props.state.fan.curves.gpu2),
);

watch(
  isCurveDirty,
  (dirty) => {
    emit('dirty-change', dirty);
  },
  { immediate: true },
);

watch(
  () => props.state.fan.curves,
  (v) => {
    if (!isCurveDirty.value) {
      draftCurves.value = cloneCurveSet(v);
    }
  },
  { deep: true },
);

watch(
  () => props.state.fan.offset_pct,
  (v) => {
    if (!offsetDragging.value && !offsetSaving.value) {
      draftOffset.value = v;
    }
  },
);

watch(
  () => props.state.fan.antidust,
  (v) => {
    if (!scheduleSaving.value && !isAntiDustDirty.value) {
      draftAntiDust.value = cloneAntiDust(v);
      lastSyncedAntiDust.value = cloneAntiDust(v);
    }
  },
  { deep: true },
);

onUnmounted(() => {
  emit('dirty-change', false);
});

const fanChannels = computed<{ key: FanChannel; label: string }[]>(() => {
  const channels: { key: FanChannel; label: string }[] = [{ key: 'cpu', label: 'CPU 风扇' }];
  if (props.state.capabilities.fan_count >= 2) {
    channels.push({ key: 'gpu1', label: 'GPU 风扇' });
  }
  if (props.state.capabilities.fan_count >= 3) {
    channels.push({ key: 'gpu2', label: 'GPU2 风扇' });
  }
  return channels;
});

watch(fanChannels, (list) => {
  if (!list.some((c) => c.key === selectedChannel.value)) {
    selectedChannel.value = 'cpu';
  }
});

const activeCurve = computed<FanCurve4>(() => draftCurves.value[selectedChannel.value]);
const liveTemp = computed(() =>
  selectedChannel.value === 'cpu'
    ? props.state.telemetry.cpu_temp_c
    : props.state.telemetry.gpu_temp_c,
);
const liveDuty = computed(() => {
  if (selectedChannel.value === 'cpu') return props.state.telemetry.fan_cpu_duty_pct;
  if (selectedChannel.value === 'gpu2') return props.state.telemetry.fan_gpu2_duty_pct;
  return props.state.telemetry.fan_gpu1_duty_pct;
});

const currentFanModeLabel = computed(() => FAN_MODE_LABELS[props.state.fan.mode]);

const ALL_FAN_MODES: readonly FanModeOption[] = [
  { id: 0, key: 'auto', title: '自动', sub: '按机身温度自动调速' },
  { id: 1, key: 'max', title: '最大转速', sub: '全速强冷散热' },
  { id: 3, key: 'silent', title: '静音', sub: '压低转速优先静音' },
  { id: 5, key: 'max_q', title: '低噪节能', sub: '低噪能效温控策略' },
  { id: 6, key: 'custom', title: '自定义曲线', sub: '按下方 4 节点曲线运行' },
  { id: 7, key: 'turbo', title: '狂暴强冷', sub: '高负载峰值强效散热' },
];

const fanModes = computed(() =>
  ALL_FAN_MODES.filter((m) => {
    if (m.id === 3 && !props.state.capabilities.support_silent_fan) return false;
    if (m.id === 5 && !props.state.capabilities.support_maxq) return false;
    if (m.id === 6 && !props.state.capabilities.support_custom_fan) return false;
    return true;
  }),
);

const CURVE_TEMPLATES: readonly CurveTemplate[] = [
  { id: 'silent', label: '静音平缓', t2: 65, d2: 38, t3: 85, d3: 65 },
  { id: 'balanced', label: '均衡温控', t2: 60, d2: 50, t3: 80, d3: 76 },
  { id: 'aggressive', label: '激进强冷', t2: 50, d2: 62, t3: 70, d3: 88 },
];

// SVG geometry helpers (X: temp 30..100 -> 45..455; Y: duty 0..100 -> 205..25)
function tx(t: number): number {
  return 45 + ((t - 30) / 70) * 410;
}
function dy(d: number): number {
  return 205 - (d / 100) * 180;
}
function invTx(x: number): number {
  return 30 + ((x - 45) / 410) * 70;
}
function invDy(y: number): number {
  return ((205 - y) / 180) * 100;
}

const polylinePoints = computed(() => {
  const c = activeCurve.value;
  return `${tx(c.t1)},${dy(c.d1)} ${tx(c.t2)},${dy(c.d2)} ${tx(c.t3)},${dy(c.d3)} ${tx(c.t4)},${dy(c.d4)}`;
});

const areaPoints = computed(() => {
  const c = activeCurve.value;
  return `${tx(c.t1)},205 ${polylinePoints.value} ${tx(c.t4)},205`;
});

const clampedLiveTemp = computed(() => Math.max(30, Math.min(100, liveTemp.value)));

function enforceMonotonic() {
  const c = draftCurves.value[selectedChannel.value];
  const def = props.state.fan.curves[selectedChannel.value];
  const tMax2 = Math.min(85, c.t4 - 10);
  const tMax3 = Math.min(95, c.t4 - 5);
  const dMax2 = Math.min(96, c.d4 - 4);
  const dMax3 = Math.min(99, c.d4 - 1);
  c.t2 = clampInt(c.t2, c.t1 + 5, tMax2, def.t2);
  c.t3 = clampInt(c.t3, c.t2 + 5, tMax3, def.t3);
  c.d2 = clampInt(c.d2, c.d1 + 2, dMax2, def.d2);
  c.d3 = clampInt(c.d3, c.d2 + 2, dMax3, def.d3);
}

function pointerToSvg(e: PointerEvent): { x: number; y: number } | null {
  const svg = svgRef.value;
  if (!svg) return null;
  const ctm = svg.getScreenCTM();
  if (ctm) {
    const pt = svg.createSVGPoint();
    pt.x = e.clientX;
    pt.y = e.clientY;
    const local = pt.matrixTransform(ctm.inverse());
    return { x: local.x, y: local.y };
  }
  const rect = svg.getBoundingClientRect();
  if (rect.width <= 0 || rect.height <= 0) return null;
  return {
    x: ((e.clientX - rect.left) / rect.width) * 480,
    y: ((e.clientY - rect.top) / rect.height) * 235,
  };
}

function onNodePointerDown(node: DragNode, e: PointerEvent) {
  e.preventDefault();
  draggingNode.value = node;
  if (e.currentTarget instanceof Element) {
    e.currentTarget.setPointerCapture(e.pointerId);
  }
}

function onNodePointerMove(e: PointerEvent) {
  const node = draggingNode.value;
  if (!node) return;
  const pt = pointerToSvg(e);
  if (!pt) return;

  const c = draftCurves.value[selectedChannel.value];
  const nextTemp = Math.round(invTx(pt.x));
  const nextDuty = Math.round(invDy(pt.y));

  if (node === 'n2') {
    c.t2 = Math.min(c.t3 - 5, nextTemp);
    c.d2 = Math.min(c.d3 - 2, nextDuty);
  } else {
    c.t3 = nextTemp;
    c.d3 = nextDuty;
  }
  enforceMonotonic();
}

function onNodePointerUp(e: PointerEvent) {
  if (e.currentTarget instanceof Element && e.currentTarget.hasPointerCapture(e.pointerId)) {
    e.currentTarget.releasePointerCapture(e.pointerId);
  }
  draggingNode.value = null;
}

function applyCurveTemplate(tpl: CurveTemplate) {
  const c = draftCurves.value[selectedChannel.value];
  c.t2 = tpl.t2;
  c.d2 = tpl.d2;
  c.t3 = tpl.t3;
  c.d3 = tpl.d3;
  enforceMonotonic();
}

function loadDefaultCurve() {
  draftCurves.value[selectedChannel.value] = cloneCurve(
    props.state.fan.default_curves[selectedChannel.value],
  );
  enforceMonotonic();
}

function revertCurves() {
  draftCurves.value = cloneCurveSet(props.state.fan.curves);
}

async function applyFanMode(id: number) {
  if (modeBusy.value) return;
  modeBusy.value = true;
  try {
    const res = await ccApi.setFanMode(id);
    emit('status', res);
    emit('refresh');
  } catch (err: unknown) {
    emit('status', { ok: false, verified: false, message: formatError(err) });
  } finally {
    modeBusy.value = false;
  }
}

async function saveCurve(): Promise<boolean> {
  if (savingCurve.value) return false;
  enforceMonotonic();
  if (!isCurveDirty.value) return true;
  savingCurve.value = true;
  try {
    const res = await ccApi.setFanCurves(draftCurves.value);
    const plainRes: WriteVerifyResult = res.ok
      ? {
          ok: true,
          verified: res.verified,
          message: res.verified
            ? '自定义温控曲线已保存并生效'
            : '自定义温控曲线已下发并保存到本地配置',
        }
      : res;
    emit('status', plainRes);
    if (res.ok) {
      emit('refresh');
    }
    return res.ok;
  } catch (err: unknown) {
    emit('status', { ok: false, verified: false, message: `保存温控曲线失败：${formatError(err)}` });
    return false;
  } finally {
    savingCurve.value = false;
  }
}

defineExpose({
  saveDirty: saveCurve,
});

async function commitOffset() {
  offsetDragging.value = false;
  if (offsetSaving.value) return;
  draftOffset.value = clampInt(draftOffset.value, 0, 100, props.state.fan.offset_pct);
  offsetSaving.value = true;
  try {
    const res = await ccApi.setFanOffset(draftOffset.value);
    emit('status', res);
    emit('refresh');
  } catch (err: unknown) {
    draftOffset.value = props.state.fan.offset_pct;
    emit('status', { ok: false, verified: false, message: formatError(err) });
  } finally {
    offsetSaving.value = false;
  }
}

function clampAntiDustHour(): number {
  const safe = clampInt(draftAntiDust.value.hour, 0, 23, lastSyncedAntiDust.value.hour);
  draftAntiDust.value.hour = safe;
  return safe;
}

async function runAntiDust() {
  if (antidustBusy.value || props.state.fan.antidust.running) return;
  antidustBusy.value = true;
  try {
    const res = await ccApi.runAntidustNow();
    emit('status', res);
    emit('refresh');
  } catch (err: unknown) {
    emit('status', { ok: false, verified: false, message: formatError(err) });
  } finally {
    antidustBusy.value = false;
  }
}

async function saveAntiDustSchedule() {
  if (scheduleSaving.value) return;
  clampAntiDustHour();
  scheduleSaving.value = true;
  const payload = cloneAntiDust(draftAntiDust.value);
  try {
    const res = await ccApi.setAntidustSchedule(payload);
    if (res.ok) {
      lastSyncedAntiDust.value = cloneAntiDust(payload);
    }
    emit('status', res);
    emit('refresh');
  } catch (err: unknown) {
    emit('status', { ok: false, verified: false, message: formatError(err) });
  } finally {
    scheduleSaving.value = false;
  }
}

const DAYS_LABELS: readonly string[] = ['日', '一', '二', '三', '四', '五', '六'];

function toggleDay(bit: number) {
  draftAntiDust.value.day_mask ^= 1 << bit;
}
</script>

<template>
  <div class="stack">
    <!-- Fan Mode Selector -->
    <div class="card">
      <div class="card-header">
        <div>
          <div class="card-title">散热模式</div>
          <div class="card-sub">
            CPU {{ state.telemetry.fan_cpu_rpm }} RPM ({{ state.telemetry.fan_cpu_duty_pct }}%)
            <template v-if="state.capabilities.fan_count >= 2">
              · GPU {{ state.telemetry.fan_gpu1_rpm }} RPM ({{ state.telemetry.fan_gpu1_duty_pct }}%)
            </template>
            <template v-if="state.capabilities.fan_count >= 3">
              · GPU2 {{ state.telemetry.fan_gpu2_rpm }} RPM ({{ state.telemetry.fan_gpu2_duty_pct }}%)
            </template>
          </div>
        </div>
        <span class="badge accent">当前：{{ currentFanModeLabel }}</span>
      </div>
      <div class="seg-group" :class="'cols-' + fanModes.length">
        <button
          v-for="fm in fanModes"
          :key="fm.id"
          type="button"
          class="seg-btn"
          :class="{ active: state.fan.mode === fm.key }"
          :disabled="modeBusy"
          @click="applyFanMode(fm.id)"
        >
          <span class="seg-btn-title">{{ fm.title }}</span>
          <span class="seg-btn-desc">{{ fm.sub }}</span>
        </button>
      </div>
    </div>

    <!-- Interactive Curve Editor + Side Controls -->
    <div :class="state.capabilities.support_custom_fan ? 'grid-2' : 'stack'">
      <div v-if="state.capabilities.support_custom_fan" class="card">
        <div class="card-header">
          <div>
            <div class="card-title">自定义温控曲线</div>
            <div class="card-sub">可直接拖动图中节点 2、节点 3，或使用下方滑块精细调整</div>
          </div>
          <div class="row" style="gap: 6px;">
            <button
              v-for="ch in fanChannels"
              :key="ch.key"
              type="button"
              class="btn sm"
              :class="{ primary: selectedChannel === ch.key }"
              @click="selectedChannel = ch.key"
            >
              {{ ch.label }}
            </button>
          </div>
        </div>

        <!-- Curve Presets (draft only) -->
        <div class="row-between" style="margin-bottom: 12px;">
          <div class="row" style="gap: 6px;">
            <button
              v-for="tpl in CURVE_TEMPLATES"
              :key="tpl.id"
              type="button"
              class="btn sm"
              @click="applyCurveTemplate(tpl)"
            >
              {{ tpl.label }}
            </button>
          </div>
          <button type="button" class="btn sm" @click="loadDefaultCurve">恢复出厂默认</button>
        </div>

        <svg ref="svgRef" viewBox="0 0 480 235" class="fan-curve-svg">
          <!-- Subtle grid lines -->
          <g stroke="rgba(255,255,255,0.06)" stroke-width="1">
            <line v-for="d in [25, 50, 75, 100]" :key="'h' + d" x1="45" :y1="dy(d)" x2="455" :y2="dy(d)" />
            <line v-for="t in [40, 60, 80, 100]" :key="'v' + t" :x1="tx(t)" y1="25" :x2="tx(t)" y2="205" />
          </g>
          <!-- Axis labels -->
          <g fill="#687487" font-size="10" font-family="monospace">
            <text v-for="d in [0, 25, 50, 75, 100]" :key="'dl' + d" x="8" :y="dy(d) + 4">{{ d }}%</text>
            <text v-for="t in [30, 40, 60, 80, 100]" :key="'tl' + t" :x="tx(t) - 10" y="224">{{ t }}°C</text>
          </g>
          <!-- Filled area -->
          <polygon :points="areaPoints" fill="rgba(var(--accent-rgb), 0.14)" />
          <!-- Curve line -->
          <polyline
            :points="polylinePoints"
            fill="none"
            stroke="var(--accent)"
            stroke-width="2.5"
            stroke-linejoin="round"
          />
          <!-- Live temp indicator -->
          <line
            :x1="tx(clampedLiveTemp)"
            y1="25"
            :x2="tx(clampedLiveTemp)"
            y2="205"
            stroke="#22c55e"
            stroke-dasharray="3,3"
            stroke-width="1.2"
          />
          <circle :cx="tx(clampedLiveTemp)" :cy="dy(liveDuty)" r="4.5" fill="#22c55e" />

          <!-- Locked Endpoint Node 1 -->
          <circle :cx="tx(activeCurve.t1)" :cy="dy(activeCurve.d1)" r="5" fill="#687487" stroke="#fff" stroke-width="1.5" />

          <!-- Draggable Node 2 -->
          <g
            class="fan-node-group"
            :class="{ dragging: draggingNode === 'n2' }"
            @pointerdown="onNodePointerDown('n2', $event)"
            @pointermove="onNodePointerMove"
            @pointerup="onNodePointerUp"
            @pointercancel="onNodePointerUp"
          >
            <circle :cx="tx(activeCurve.t2)" :cy="dy(activeCurve.d2)" r="16" fill="transparent" />
            <circle
              v-if="draggingNode === 'n2'"
              :cx="tx(activeCurve.t2)"
              :cy="dy(activeCurve.d2)"
              r="12"
              fill="rgba(var(--accent-rgb), 0.25)"
            />
            <circle
              :cx="tx(activeCurve.t2)"
              :cy="dy(activeCurve.d2)"
              :r="draggingNode === 'n2' ? 8 : 6.5"
              fill="var(--accent)"
              stroke="#fff"
              stroke-width="2"
            />
            <text
              :x="tx(activeCurve.t2)"
              :y="Math.max(18, dy(activeCurve.d2) - 12)"
              text-anchor="middle"
              fill="#eef2f7"
              font-size="10"
              font-family="monospace"
            >
              {{ activeCurve.t2 }}°C / {{ activeCurve.d2 }}%
            </text>
          </g>

          <!-- Draggable Node 3 -->
          <g
            class="fan-node-group"
            :class="{ dragging: draggingNode === 'n3' }"
            @pointerdown="onNodePointerDown('n3', $event)"
            @pointermove="onNodePointerMove"
            @pointerup="onNodePointerUp"
            @pointercancel="onNodePointerUp"
          >
            <circle :cx="tx(activeCurve.t3)" :cy="dy(activeCurve.d3)" r="16" fill="transparent" />
            <circle
              v-if="draggingNode === 'n3'"
              :cx="tx(activeCurve.t3)"
              :cy="dy(activeCurve.d3)"
              r="12"
              fill="rgba(var(--accent-rgb), 0.25)"
            />
            <circle
              :cx="tx(activeCurve.t3)"
              :cy="dy(activeCurve.d3)"
              :r="draggingNode === 'n3' ? 8 : 6.5"
              fill="var(--accent)"
              stroke="#fff"
              stroke-width="2"
            />
            <text
              :x="tx(activeCurve.t3)"
              :y="Math.max(18, dy(activeCurve.d3) - 12)"
              text-anchor="middle"
              fill="#eef2f7"
              font-size="10"
              font-family="monospace"
            >
              {{ activeCurve.t3 }}°C / {{ activeCurve.d3 }}%
            </text>
          </g>

          <!-- Locked Endpoint Node 4 -->
          <circle :cx="tx(activeCurve.t4)" :cy="dy(activeCurve.d4)" r="5" fill="#687487" stroke="#fff" stroke-width="1.5" />
        </svg>

        <div class="grid-2" style="margin-top: 14px;">
          <div class="stack" style="gap: 8px;">
            <div class="row-between">
              <span style="font-weight: 600;">节点 2 温度</span>
              <span class="badge">{{ activeCurve.t2 }} °C</span>
            </div>
            <input
              type="range"
              :min="activeCurve.t1 + 5"
              :max="activeCurve.t3 - 5"
              step="1"
              v-model.number="activeCurve.t2"
              @input="enforceMonotonic"
            />
            <div class="row-between">
              <span style="font-weight: 600;">节点 2 转速</span>
              <span class="badge accent">{{ activeCurve.d2 }} %</span>
            </div>
            <input
              type="range"
              :min="activeCurve.d1 + 2"
              :max="activeCurve.d3 - 2"
              step="1"
              v-model.number="activeCurve.d2"
              @input="enforceMonotonic"
            />
          </div>

          <div class="stack" style="gap: 8px;">
            <div class="row-between">
              <span style="font-weight: 600;">节点 3 温度</span>
              <span class="badge">{{ activeCurve.t3 }} °C</span>
            </div>
            <input
              type="range"
              :min="activeCurve.t2 + 5"
              :max="Math.min(95, activeCurve.t4 - 5)"
              step="1"
              v-model.number="activeCurve.t3"
              @input="enforceMonotonic"
            />
            <div class="row-between">
              <span style="font-weight: 600;">节点 3 转速</span>
              <span class="badge accent">{{ activeCurve.d3 }} %</span>
            </div>
            <input
              type="range"
              :min="activeCurve.d2 + 2"
              :max="Math.min(99, activeCurve.d4 - 1)"
              step="1"
              v-model.number="activeCurve.d3"
              @input="enforceMonotonic"
            />
          </div>
        </div>
      </div>

      <!-- Right Column: Fan Offset + Optional Anti-Dust -->
      <div class="stack">
        <div v-if="state.capabilities.support_fan_offset" class="card">
          <div class="card-header">
            <div>
              <div class="card-title">风扇转速全局偏移</div>
              <div class="card-sub">在自动温控基础上整体提升散热转速，松手即生效</div>
            </div>
            <span class="badge accent">{{ offsetSaving ? '应用中...' : '+' + draftOffset + '%' }}</span>
          </div>
          <input
            type="range"
            min="0"
            max="100"
            step="5"
            :disabled="offsetSaving"
            v-model.number="draftOffset"
            @input="offsetDragging = true"
            @change="commitOffset"
          />
          <div class="row-between" style="margin-top: 10px;">
            <span class="card-sub">0% 为出厂标准</span>
            <span class="card-sub">100% 为最大额外增幅</span>
          </div>
        </div>

        <!-- Anti-Dust Fan: completely omitted when unsupported -->
        <div v-if="state.capabilities.support_antidust" class="card">
          <div class="card-header">
            <div>
              <div class="card-title">防尘反转清灰</div>
              <div class="card-sub">短时脉冲反转排出风道积灰（风扇高负载时自动保护暂停）</div>
            </div>
            <span class="badge" :class="state.fan.antidust.running ? 'warn' : 'ok'">
              {{ state.fan.antidust.running ? '清灰运行中...' : '就绪' }}
            </span>
          </div>

          <div class="row-between" style="margin-bottom: 14px;">
            <span class="card-sub">建议在机身低温、轻负载时执行</span>
            <button
              type="button"
              class="btn primary"
              :disabled="antidustBusy || state.fan.antidust.running"
              @click="runAntiDust"
            >
              <span v-if="antidustBusy" class="spinner"></span>
              <span>{{ antidustBusy ? '启动中...' : '立即清灰' }}</span>
            </button>
          </div>

          <div class="stack" style="gap: 10px; padding-top: 12px; border-top: 1px solid var(--border-hairline);">
            <div class="row-between">
              <span style="font-weight: 600;">开机 / 休眠唤醒后自动清灰</span>
              <button
                type="button"
                class="switch"
                :class="{ on: draftAntiDust.run_on_resume }"
                :aria-pressed="draftAntiDust.run_on_resume"
                @click="draftAntiDust.run_on_resume = !draftAntiDust.run_on_resume"
              >
                <span class="switch-knob"></span>
              </button>
            </div>
            <div class="row-between">
              <span style="font-weight: 600;">每周定时计划</span>
              <div class="row" style="gap: 5px;">
                <button
                  v-for="(d, idx) in DAYS_LABELS"
                  :key="idx"
                  type="button"
                  class="btn sm"
                  :class="{ primary: (draftAntiDust.day_mask & (1 << idx)) !== 0 }"
                  @click="toggleDay(idx)"
                >
                  {{ d }}
                </button>
              </div>
            </div>
            <div class="row-between">
              <span style="font-weight: 600;">执行时刻（0–23 时）</span>
              <div class="row">
                <input
                  type="number"
                  min="0"
                  max="23"
                  v-model.number="draftAntiDust.hour"
                  style="width: 74px;"
                  @change="clampAntiDustHour"
                  @blur="clampAntiDustHour"
                />
                <button
                  type="button"
                  class="btn sm primary"
                  :disabled="scheduleSaving"
                  @click="saveAntiDustSchedule"
                >
                  {{ scheduleSaving ? '保存中...' : '保存定时' }}
                </button>
              </div>
            </div>
          </div>
        </div>

        <!-- Progressive Disclosure Technical Details -->
        <details class="tech-fold">
          <summary>查看底层硬件详情</summary>
          <div class="tech-fold-body" style="grid-template-columns: 1fr;">
            <div class="tech-kv">
              <span class="tech-k">起点保护节点 (T1 / D1)</span>
              <span class="tech-v">{{ activeCurve.t1 }}°C / {{ activeCurve.d1 }}%（固件锁定）</span>
            </div>
            <div class="tech-kv">
              <span class="tech-k">高温保护节点 (T4 / D4)</span>
              <span class="tech-v">{{ activeCurve.t4 }}°C / {{ activeCurve.d4 }}%（固件锁定）</span>
            </div>
            <div class="tech-kv">
              <span class="tech-k">曲线执行方式</span>
              <span class="tech-v">{{ state.fan.software_curve_fallback ? '软件兜底调速' : 'EC 硬件温控表' }}</span>
            </div>
          </div>
        </details>
      </div>
    </div>

    <UnsavedBar
      :visible="isCurveDirty"
      :loading="savingCurve"
      message="温控曲线有未保存修改，应用后将自动切换至自定义曲线模式"
      @apply="saveCurve"
      @revert="revertCurves"
    />
  </div>
</template>
