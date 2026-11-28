<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import type { EnergySaveProfile, FullControlCenterState, WriteVerifyResult } from '../api/ipc';
import { ccApi, clampInt, formatError } from '../api/ipc';
import DarkSelect from '../components/DarkSelect.vue';
import type { DarkSelectOption } from '../components/DarkSelect.vue';

const props = defineProps<{ state: FullControlCenterState }>();
const emit = defineEmits<{
  (e: 'status', res: WriteVerifyResult): void;
  (e: 'refresh'): void;
  (e: 'dirty-change', dirty: boolean): void;
}>();

function cloneEnergyProfiles(list: EnergySaveProfile[]): EnergySaveProfile[] {
  return list.map((p) => ({
    name: p.name,
    everyday: p.everyday,
    days_mask: p.days_mask,
    schedule1_enabled: p.schedule1_enabled,
    schedule1_start_hour: p.schedule1_start_hour,
    schedule1_end_hour: p.schedule1_end_hour,
    schedule2_enabled: p.schedule2_enabled,
    schedule2_start_hour: p.schedule2_start_hour,
    schedule2_end_hour: p.schedule2_end_hour,
    battery_auto: p.battery_auto,
    discharge_limit_pct: p.discharge_limit_pct,
    charge_limit_pct: p.charge_limit_pct,
  }));
}

type EnergyNumericField =
  | 'schedule1_start_hour'
  | 'schedule1_end_hour'
  | 'schedule2_start_hour'
  | 'schedule2_end_hour'
  | 'discharge_limit_pct'
  | 'charge_limit_pct';

const ENERGY_FIELD_BOUNDS: Record<EnergyNumericField, { min: number; max: number; fallback: number }> = {
  schedule1_start_hour: { min: 0, max: 22, fallback: 9 },
  schedule1_end_hour: { min: 1, max: 23, fallback: 18 },
  schedule2_start_hour: { min: 0, max: 22, fallback: 19 },
  schedule2_end_hour: { min: 1, max: 23, fallback: 22 },
  discharge_limit_pct: { min: 20, max: 90, fallback: 40 },
  charge_limit_pct: { min: 50, max: 100, fallback: 80 },
};

const ENERGY_NUMERIC_FIELDS: readonly EnergyNumericField[] = [
  'schedule1_start_hour',
  'schedule1_end_hour',
  'schedule2_start_hour',
  'schedule2_end_hour',
  'discharge_limit_pct',
  'charge_limit_pct',
];

function sanitizeEnergyProfile(p: EnergySaveProfile, baseline?: EnergySaveProfile): EnergySaveProfile {
  const next: EnergySaveProfile = { ...p };
  for (const field of ENERGY_NUMERIC_FIELDS) {
    const b = ENERGY_FIELD_BOUNDS[field];
    next[field] = clampInt(next[field], b.min, b.max, baseline?.[field] ?? b.fallback);
  }
  return next;
}

function energyProfilesEqual(a: EnergySaveProfile[], b: EnergySaveProfile[]): boolean {
  if (a.length !== b.length) return false;
  return a.every((p, idx) => {
    const q = b[idx];
    return (
      p.name === q.name &&
      p.everyday === q.everyday &&
      p.days_mask === q.days_mask &&
      p.schedule1_enabled === q.schedule1_enabled &&
      p.schedule1_start_hour === q.schedule1_start_hour &&
      p.schedule1_end_hour === q.schedule1_end_hour &&
      p.schedule2_enabled === q.schedule2_enabled &&
      p.schedule2_start_hour === q.schedule2_start_hour &&
      p.schedule2_end_hour === q.schedule2_end_hour &&
      p.battery_auto === q.battery_auto &&
      p.discharge_limit_pct === q.discharge_limit_pct &&
      p.charge_limit_pct === q.charge_limit_pct
    );
  });
}

// Battery charge limits (instant apply)
const limitEnabled = ref(props.state.battery.charge_limit_enabled);
const chargeMode = ref(props.state.battery.charge_mode);
const startPct = ref(props.state.battery.charge_start_pct);
const stopPct = ref(props.state.battery.charge_stop_pct);
const limitsBusy = ref(false);
const refreshBusy = ref(false);
const energyBusy = ref(false);
const rateBusy = ref(false);

watch(
  () => props.state.battery,
  (b) => {
    if (!limitsBusy.value) {
      limitEnabled.value = b.charge_limit_enabled;
      chargeMode.value = b.charge_mode;
      startPct.value = b.charge_start_pct;
      stopPct.value = b.charge_stop_pct;
    }
  },
  { deep: true }
);

const batteryStatusText = computed(() => {
  switch (props.state.battery.status) {
    case 'Charging':
      return '充电中';
    case 'Discharging':
      return '放电中';
    case 'Full':
      return '已充满';
    case 'Not charging':
      return '已停止充电';
    default:
      return '正常';
  }
});

interface VerdictDisplay {
  label: string;
  cls: 'ok' | 'warn' | 'danger';
  hint: string;
}

const verdictMap: Record<string, VerdictDisplay> = {
  healthy: {
    label: '电池健康',
    cls: 'ok',
    hint: '容量保持良好，日常插电可开启 70–80% 护电进一步延缓老化。',
  },
  deteriorated: {
    label: '有所衰减',
    cls: 'warn',
    hint: '电池已有轻度损耗，建议长期插电时启用护电上限以减缓衰退。',
  },
  need_replacement: {
    label: '建议更换',
    cls: 'danger',
    hint: '电池可用容量明显下降，离电续航会大幅缩短，建议联系售后更换。',
  },
  permanent_failure: {
    label: '建议更换',
    cls: 'danger',
    hint: '检测到电池保护锁定或硬件异常，请尽快检修或更换新电池。',
  },
  no_battery: {
    label: '未检测到电池',
    cls: 'warn',
    hint: '当前未检测到内置电池，设备正由外接电源直接供电。',
  },
};

const verdict = computed(() => verdictMap[props.state.battery.verdict] || verdictMap.healthy);

const supportsRefresh = computed(() => props.state.capabilities.support_battery_refresh === true);

const refreshStageLabel = computed(() => {
  switch (props.state.battery.refresh_stage) {
    case 'idle':
      return '待机中';
    case 'discharge1':
      return '第 1 阶段放电中';
    case 'charge1':
      return '第 1 阶段充电中';
    case 'discharge2':
      return '第 2 阶段放电中';
    case 'charge2':
      return '第 2 阶段充满中';
    case 'finished':
      return '已完成校准';
    case 'cancelled':
      return '已取消';
    default:
      return '运行中';
  }
});

const isRefreshing = computed(
  () => !['idle', 'finished', 'cancelled'].includes(props.state.battery.refresh_stage)
);

const elapsedText = computed(() => {
  const s = props.state.battery.refresh_elapsed_secs;
  const hh = String(Math.floor(s / 3600)).padStart(2, '0');
  const mm = String(Math.floor((s % 3600) / 60)).padStart(2, '0');
  const ss = String(s % 60).padStart(2, '0');
  return `${hh}:${mm}:${ss}`;
});

function selectPreset(mode: string, enabled: boolean, st: number, sp: number) {
  if (limitsBusy.value) return;
  chargeMode.value = mode;
  limitEnabled.value = enabled;
  startPct.value = st;
  stopPct.value = sp;
  void applyLimits();
}

const startOptions = computed<readonly DarkSelectOption<number>[]>(() =>
  props.state.battery.valid_start_steps.map((s) => ({ value: s, label: `${s}%` }))
);
const stopOptions = computed<readonly DarkSelectOption<number>[]>(() =>
  props.state.battery.valid_stop_steps.map((s) => ({ value: s, label: `${s}%` }))
);

function onCustomStartChange() {
  chargeMode.value = 'custom';
  limitEnabled.value = true;
  if (stopPct.value <= startPct.value) {
    const nextStop = props.state.battery.valid_stop_steps.find((s) => s > startPct.value);
    stopPct.value = nextStop ?? Math.min(100, startPct.value + 10);
  }
  void applyLimits();
}

function onCustomStopChange() {
  chargeMode.value = 'custom';
  limitEnabled.value = true;
  if (stopPct.value <= startPct.value) {
    const validStarts = props.state.battery.valid_start_steps.filter((s) => s < stopPct.value);
    startPct.value = validStarts.length ? validStarts[validStarts.length - 1] : Math.max(40, stopPct.value - 10);
  }
  void applyLimits();
}

async function applyLimits() {
  if (stopPct.value <= startPct.value) {
    stopPct.value = Math.min(100, startPct.value + 10);
  }
  limitsBusy.value = true;
  try {
    const res = await ccApi.setChargeLimits(limitEnabled.value, chargeMode.value, startPct.value, stopPct.value);
    emit('status', res);
    emit('refresh');
  } catch (err: unknown) {
    emit('status', { ok: false, verified: false, message: formatError(err) });
  } finally {
    limitsBusy.value = false;
  }
}

async function startRefresh() {
  if (refreshBusy.value) return;
  refreshBusy.value = true;
  try {
    const res = await ccApi.startBatteryRefresh();
    emit('status', res);
    emit('refresh');
  } catch (err: unknown) {
    emit('status', { ok: false, verified: false, message: formatError(err) });
  } finally {
    refreshBusy.value = false;
  }
}

async function stopRefresh() {
  if (refreshBusy.value) return;
  refreshBusy.value = true;
  try {
    const res = await ccApi.stopBatteryRefresh();
    emit('status', res);
    emit('refresh');
  } catch (err: unknown) {
    emit('status', { ok: false, verified: false, message: formatError(err) });
  } finally {
    refreshBusy.value = false;
  }
}

// Refresh rate & Power plan & Power history
const chartMode = ref<'sec' | 'min'>('sec');
const running = ref(props.state.energy_save.utility_running);
const locked = ref(props.state.energy_save.locked);
const powerPlan = ref(props.state.energy_save.power_plan);
const activeIdx = ref(props.state.energy_save.active_profile_idx);
const profiles = ref<EnergySaveProfile[]>(cloneEnergyProfiles(props.state.energy_save.profiles));
const lastSyncedActiveIdx = ref(props.state.energy_save.active_profile_idx);
const lastSyncedProfiles = ref<EnergySaveProfile[]>(cloneEnergyProfiles(props.state.energy_save.profiles));

const isEnergyProfilesDirty = computed(
  () =>
    activeIdx.value !== lastSyncedActiveIdx.value ||
    !energyProfilesEqual(profiles.value, lastSyncedProfiles.value),
);

watch(
  () => props.state.energy_save,
  (es) => {
    if (energyBusy.value) return;
    running.value = es.utility_running;
    locked.value = es.locked;
    powerPlan.value = es.power_plan;
    if (!isEnergyProfilesDirty.value) {
      activeIdx.value = es.active_profile_idx;
      profiles.value = cloneEnergyProfiles(es.profiles);
      lastSyncedActiveIdx.value = es.active_profile_idx;
      lastSyncedProfiles.value = cloneEnergyProfiles(es.profiles);
    }
  },
  { deep: true }
);

const curProfile = computed(() => profiles.value[activeIdx.value] || profiles.value[0]);

function clampProfileField(field: EnergyNumericField) {
  const p = curProfile.value;
  if (!p) return;
  const b = ENERGY_FIELD_BOUNDS[field];
  const baseline = lastSyncedProfiles.value[activeIdx.value]?.[field] ?? b.fallback;
  p[field] = clampInt(p[field], b.min, b.max, baseline);
}

const sortedRefreshRates = computed(() => {
  const unique = Array.from(new Set(props.state.energy_save.available_refresh_rates_hz));
  unique.sort((a, b) => a - b);
  return unique.length ? unique : [60, 144];
});

const minRefreshHz = computed(() => sortedRefreshRates.value[0]);

async function selectRefreshRate(hz: number) {
  if (rateBusy.value || hz === props.state.energy_save.current_refresh_rate_hz) return;
  rateBusy.value = true;
  const enableLow = hz <= minRefreshHz.value && sortedRefreshRates.value.length > 1;
  try {
    const res = await ccApi.setLowRefreshRate(enableLow);
    emit('status', res);
    emit('refresh');
  } catch (err: unknown) {
    emit('status', { ok: false, verified: false, message: formatError(err) });
  } finally {
    rateBusy.value = false;
  }
}

const samples = computed(() =>
  chartMode.value === 'sec' ? props.state.energy_save.power_history_sec : props.state.energy_save.power_history_min
);

const maxWatts = computed(() => {
  const m = Math.max(40, ...samples.value.map((s) => s.watts));
  return Math.ceil(m / 20) * 20;
});

const chartPolyline = computed(() => {
  const list = samples.value;
  if (list.length < 2) return '';
  return list
    .map((s, i) => {
      const x = 40 + (i / Math.max(1, list.length - 1)) * 520;
      const y = 145 - (s.watts / maxWatts.value) * 125;
      return `${x.toFixed(1)},${y.toFixed(1)}`;
    })
    .join(' ');
});

const dayNames = ['日', '一', '二', '三', '四', '五', '六'];
function toggleDay(bit: number) {
  if (locked.value || !curProfile.value) return;
  curProfile.value.everyday = false;
  curProfile.value.days_mask ^= 1 << bit;
}

async function saveAndApply(nextRunning?: boolean) {
  if (energyBusy.value) return;
  if (typeof nextRunning === 'boolean') running.value = nextRunning;
  const sanitizedProfiles = profiles.value.map((p, idx) =>
    sanitizeEnergyProfile(p, lastSyncedProfiles.value[idx] ?? p)
  );
  profiles.value = sanitizedProfiles;
  energyBusy.value = true;
  try {
    const res = await ccApi.setEnergySaveConfig(
      running.value,
      locked.value,
      activeIdx.value,
      sanitizedProfiles,
      powerPlan.value
    );
    if (res.ok) {
      lastSyncedActiveIdx.value = activeIdx.value;
      lastSyncedProfiles.value = cloneEnergyProfiles(sanitizedProfiles);
    }
    emit('status', res);
    emit('refresh');
  } catch (err: unknown) {
    emit('status', { ok: false, verified: false, message: formatError(err) });
  } finally {
    energyBusy.value = false;
  }
}

function selectPowerPlan(plan: 'power_saver' | 'balanced' | 'high_performance') {
  if (energyBusy.value) return;
  powerPlan.value = plan;
  void saveAndApply();
}
</script>

<template>
  <div class="stack">
    <!-- Top Battery Telemetry -->
    <div class="grid-4">
      <div class="card">
        <div class="card-sub">当前电量与供电</div>
        <div class="metric-val" style="margin-top: 6px;">
          {{ state.battery.capacity_pct }}<span class="metric-unit">%</span>
        </div>
        <div class="card-sub" style="margin-top: 6px;">
          {{ batteryStatusText }} · {{ state.battery.ac_online ? '外接电源已连接' : '使用电池供电' }}
        </div>
        <div class="metric-bar">
          <div class="metric-bar-fill ok" :style="{ width: state.battery.capacity_pct + '%' }"></div>
        </div>
      </div>

      <div class="card">
        <div class="card-sub">电池健康度解读</div>
        <div class="row-between" style="margin-top: 6px;">
          <div class="metric-val">{{ state.battery.health_pct }}<span class="metric-unit">%</span></div>
          <span class="badge" :class="verdict.cls">{{ verdict.label }}</span>
        </div>
        <div class="card-sub" style="margin-top: 6px;">{{ verdict.hint }}</div>
      </div>

      <div class="card">
        <div class="card-sub">实际满充 / 出厂设计容量</div>
        <div class="metric-val" style="margin-top: 6px;">
          {{ (state.battery.full_charge_capacity_mwh / 1000).toFixed(1) }}<span class="metric-unit"
            >/ {{ (state.battery.design_capacity_mwh / 1000).toFixed(1) }} Wh</span
          >
        </div>
        <div class="card-sub" style="margin-top: 6px;">
          累计循环：{{ state.battery.cycle_count_known ? `${state.battery.cycle_count} 次` : '固件未提供' }}
          <template v-if="state.battery.manufacture_date">
            · 出厂：{{ state.battery.manufacture_date }}
          </template>
        </div>
      </div>

      <div class="card">
        <div class="card-sub">实时电压与电池功率</div>
        <div class="metric-val" style="margin-top: 6px;">
          {{ (state.battery.voltage_mv / 1000).toFixed(2) }}<span class="metric-unit">V</span>
        </div>
        <div class="card-sub" style="margin-top: 6px;">实时功率：{{ state.battery.power_w.toFixed(1) }} W</div>
      </div>
    </div>

    <div class="grid-2">
      <!-- Charge Threshold -->
      <div class="card stack">
        <div class="card-header">
          <div>
            <div class="card-title">电池充电上限保护</div>
            <div class="card-sub">长期插电时限制最高电量，有效延缓电池鼓包与寿命衰减</div>
          </div>
          <span class="badge accent">{{ limitEnabled ? `${startPct}% - ${stopPct}%` : '100% 满充' }}</span>
        </div>

        <div class="seg-group cols-3">
          <button
            class="seg-btn"
            :disabled="limitsBusy"
            :class="{ active: !limitEnabled || chargeMode === 'full' }"
            @click="selectPreset('full', false, 95, 100)"
          >
            <span class="seg-btn-title">最大电量 (100%)</span>
            <span class="seg-btn-desc">出差移动使用，点选即生效</span>
          </button>
          <button
            class="seg-btn"
            :disabled="limitsBusy"
            :class="{ active: limitEnabled && chargeMode === 'balanced' }"
            @click="selectPreset('balanced', true, 70, 80)"
          >
            <span class="seg-btn-title">推荐护电 (70–80%)</span>
            <span class="seg-btn-desc">兼顾寿命与应急，点选即生效</span>
          </button>
          <button
            class="seg-btn"
            :disabled="limitsBusy"
            :class="{ active: limitEnabled && chargeMode === 'stationary' }"
            @click="selectPreset('stationary', true, 50, 60)"
          >
            <span class="seg-btn-title">常插电源 (50–60%)</span>
            <span class="seg-btn-desc">极致电池寿命，点选即生效</span>
          </button>
        </div>

        <div class="grid-2" style="padding-top: 8px; border-top: 1px solid var(--border-hairline);">
          <div>
            <div class="row-between" style="margin-bottom: 6px;">
              <span>低于此电量开始补电</span>
              <span class="badge">{{ startPct }}%</span>
            </div>
            <DarkSelect v-model="startPct" :options="startOptions" :disabled="limitsBusy" style="width: 100%;" @change="onCustomStartChange" />
          </div>
          <div>
            <div class="row-between" style="margin-bottom: 6px;">
              <span>达到此电量停止充电</span>
              <span class="badge accent">{{ stopPct }}%</span>
            </div>
            <DarkSelect v-model="stopPct" :options="stopOptions" :disabled="limitsBusy" style="width: 100%;" @change="onCustomStopChange" />
          </div>
        </div>

        <div class="card-sub">自定义阈值下拉改动后会自动立即写入，无需额外保存。</div>
      </div>

      <!-- Refresh Rate & Power Plan -->
      <div class="card stack">
        <div class="card-header">
          <div>
            <div class="card-title">屏幕刷新率与续航倾向</div>
            <div class="card-sub">离电时降低刷新率与功耗倾向可显著延长笔记本续航</div>
          </div>
          <span class="badge accent">{{ state.energy_save.current_refresh_rate_hz }} Hz</span>
        </div>

        <div>
          <div class="row-between" style="margin-bottom: 8px;">
            <span style="font-weight: 600;">屏幕刷新率（点选即生效）</span>
            <span class="card-sub">切换时屏幕可能短暂黑屏</span>
          </div>
          <div class="seg-group" :class="sortedRefreshRates.length <= 2 ? 'cols-2' : 'cols-3'">
            <button
              v-for="hz in sortedRefreshRates"
              :key="hz"
              class="seg-btn"
              :disabled="rateBusy"
              :class="{ active: state.energy_save.current_refresh_rate_hz === hz }"
              @click="selectRefreshRate(hz)"
            >
              <span class="seg-btn-title">{{ hz }} Hz</span>
              <span class="seg-btn-desc">{{ hz <= minRefreshHz && sortedRefreshRates.length > 1 ? '省电续航' : '流畅高刷' }}</span>
            </button>
          </div>
        </div>

        <div style="padding-top: 10px; border-top: 1px solid var(--border-hairline);">
          <div style="font-weight: 600; margin-bottom: 8px;">系统电源计划倾向（点选即生效）</div>
          <div class="seg-group cols-3">
            <button class="seg-btn" :disabled="energyBusy" :class="{ active: powerPlan === 'power_saver' }" @click="selectPowerPlan('power_saver')">
              <span class="seg-btn-title">节能续航</span>
              <span class="seg-btn-desc">优先降低功耗</span>
            </button>
            <button class="seg-btn" :disabled="energyBusy" :class="{ active: powerPlan === 'balanced' }" @click="selectPowerPlan('balanced')">
              <span class="seg-btn-title">均衡调度</span>
              <span class="seg-btn-desc">日常办公推荐</span>
            </button>
            <button class="seg-btn" :disabled="energyBusy" :class="{ active: powerPlan === 'high_performance' }" @click="selectPowerPlan('high_performance')">
              <span class="seg-btn-title">高性能</span>
              <span class="seg-btn-desc">积极响应负载</span>
            </button>
          </div>
        </div>
      </div>
    </div>

    <!-- Battery Calibration Wizard (only rendered when hardware supports it) -->
    <div v-if="supportsRefresh" class="card stack">
      <div class="card-header">
        <div>
          <div class="card-title">电池放电校准</div>
          <div class="card-sub">通过一次完整的受控充放电周期，让电量百分比显示更准确</div>
        </div>
        <span class="badge" :class="isRefreshing ? 'warn' : 'ok'">{{ refreshStageLabel }}</span>
      </div>

      <div class="callout">
        <div>・请确保整个过程中<strong>外接电源适配器始终保持连接</strong>。</div>
        <div>・系统会自动完成充放电切换，完整周期可能耗时数小时。</div>
        <div>・运行期间可随时点击「取消并恢复供电」立即恢复正常充电。</div>
      </div>

      <div class="row-between">
        <div>
          <div class="card-sub">
            本次已运行：<strong style="color: var(--text-primary); font-family: var(--font-mono);">{{ elapsedText }}</strong>
          </div>
          <div class="card-sub">上次校准时间：{{ state.battery.last_refresh_date || '尚未执行' }}</div>
        </div>
        <div class="row">
          <button v-if="!isRefreshing" class="btn primary" :disabled="refreshBusy" @click="startRefresh">
            {{ refreshBusy ? '启动中...' : '开始电池校准' }}
          </button>
          <button v-else class="btn danger" :disabled="refreshBusy" @click="stopRefresh">
            {{ refreshBusy ? '取消中...' : '取消并恢复供电' }}
          </button>
        </div>
      </div>
    </div>

    <!-- Live Power Consumption Monitor -->
    <div class="card">
      <div class="card-header">
        <div>
          <div class="card-title">实时整机功耗曲线</div>
          <div class="card-sub">聚合处理器、显卡与电池实时功耗 · 当前 {{ state.telemetry.total_system_power_w.toFixed(1) }} W</div>
        </div>
        <div class="row">
          <button class="btn sm" :class="{ primary: chartMode === 'sec' }" @click="chartMode = 'sec'">每秒功耗</button>
          <button class="btn sm" :class="{ primary: chartMode === 'min' }" @click="chartMode = 'min'">每分钟均值</button>
        </div>
      </div>

      <svg viewBox="0 0 580 165" class="power-chart">
        <g stroke="rgba(255,255,255,0.06)" stroke-width="1">
          <line x1="40" y1="20" x2="560" y2="20" />
          <line x1="40" y1="82" x2="560" y2="82" />
          <line x1="40" y1="145" x2="560" y2="145" />
        </g>
        <g fill="#687487" font-size="10" font-family="monospace">
          <text x="6" y="24">{{ maxWatts }}W</text>
          <text x="6" y="86">{{ Math.round(maxWatts / 2) }}W</text>
          <text x="14" y="148">0W</text>
        </g>
        <polyline v-if="chartPolyline" :points="chartPolyline" fill="none" stroke="var(--accent)" stroke-width="2.2" stroke-linejoin="round" />
        <text v-else x="225" y="88" fill="#687487" font-size="12">正在采集功耗时间序列...</text>
      </svg>
    </div>

    <!-- Peak Avoidance Scheduler folded into tech-fold -->
    <details v-if="curProfile" class="tech-fold">
      <summary>高级功能：避峰用电定时调度（{{ running ? '运行中' : '未启用' }}）</summary>
      <div class="stack" style="margin-top: 12px;">
        <div class="row-between">
          <div class="card-sub">在指定高峰时段自动切换为电池供电，避开峰谷电价</div>
          <span class="badge" :class="running ? 'ok' : ''">{{ running ? '调度运行中' : '已停止' }}</span>
        </div>

        <div class="row-between">
          <span style="font-weight: 600;">星期生效规则</span>
          <div class="row" style="gap: 5px;">
            <button class="btn sm" :class="{ primary: curProfile.everyday }" :disabled="locked" @click="curProfile.everyday = !curProfile.everyday">
              每天
            </button>
            <button
              v-for="(d, idx) in dayNames"
              :key="idx"
              class="btn sm"
              :disabled="locked"
              :class="{ primary: !curProfile.everyday && (curProfile.days_mask & (1 << idx)) !== 0 }"
              @click="toggleDay(idx)"
            >
              {{ d }}
            </button>
          </div>
        </div>

        <div class="row-between">
          <div class="row">
            <div class="switch" :class="{ on: curProfile.schedule1_enabled }" @click="!locked && (curProfile.schedule1_enabled = !curProfile.schedule1_enabled)">
              <div class="switch-knob"></div>
            </div>
            <span style="font-weight: 600;">时间段 1</span>
          </div>
          <div class="row">
            <input type="number" min="0" max="22" v-model.number="curProfile.schedule1_start_hour" :disabled="locked || !curProfile.schedule1_enabled" style="width: 64px;" @change="clampProfileField('schedule1_start_hour')" @blur="clampProfileField('schedule1_start_hour')" />
            <span>:00 —</span>
            <input type="number" min="1" max="23" v-model.number="curProfile.schedule1_end_hour" :disabled="locked || !curProfile.schedule1_enabled" style="width: 64px;" @change="clampProfileField('schedule1_end_hour')" @blur="clampProfileField('schedule1_end_hour')" />
            <span>:00</span>
          </div>
        </div>

        <div class="row-between">
          <div class="row">
            <div class="switch" :class="{ on: curProfile.schedule2_enabled }" @click="!locked && (curProfile.schedule2_enabled = !curProfile.schedule2_enabled)">
              <div class="switch-knob"></div>
            </div>
            <span style="font-weight: 600;">时间段 2</span>
          </div>
          <div class="row">
            <input type="number" min="0" max="22" v-model.number="curProfile.schedule2_start_hour" :disabled="locked || !curProfile.schedule2_enabled" style="width: 64px;" @change="clampProfileField('schedule2_start_hour')" @blur="clampProfileField('schedule2_start_hour')" />
            <span>:00 —</span>
            <input type="number" min="1" max="23" v-model.number="curProfile.schedule2_end_hour" :disabled="locked || !curProfile.schedule2_enabled" style="width: 64px;" @change="clampProfileField('schedule2_end_hour')" @blur="clampProfileField('schedule2_end_hour')" />
            <span>:00</span>
          </div>
        </div>

        <div class="grid-2">
          <div>
            <div class="card-sub" style="margin-bottom: 4px;">放电停止下限 (%)</div>
            <input type="number" min="20" max="90" v-model.number="curProfile.discharge_limit_pct" :disabled="locked" style="width: 100%;" @change="clampProfileField('discharge_limit_pct')" @blur="clampProfileField('discharge_limit_pct')" />
          </div>
          <div>
            <div class="card-sub" style="margin-bottom: 4px;">充电停止上限 (%)</div>
            <input type="number" min="50" max="100" v-model.number="curProfile.charge_limit_pct" :disabled="locked" style="width: 100%;" @change="clampProfileField('charge_limit_pct')" @blur="clampProfileField('charge_limit_pct')" />
          </div>
        </div>

        <div class="row-between">
          <button class="btn sm" :disabled="energyBusy" @click="locked = !locked; saveAndApply()">
            {{ locked ? '解锁修改' : '锁定防误改' }}
          </button>
          <div class="row">
            <button class="btn" :disabled="energyBusy" @click="saveAndApply(false)">保存配置</button>
            <button class="btn primary" :disabled="energyBusy" @click="saveAndApply(!running)">
              {{ running ? '停止调度' : '启动避峰调度' }}
            </button>
          </div>
        </div>
      </div>
    </details>

    <details class="tech-fold">
      <summary>查看底层硬件详情</summary>
      <div class="tech-fold-body">
        <div>充电控制通道：EC Block 4 (0x1F) + CMD 118 (0x06) · 支持校准：<code>{{ supportsRefresh }}</code></div>
        <div>功耗监控源：Intel RAPL + NVIDIA NVML + sysfs power_supply · 刷新率切换：xrandr / wlr-randr</div>
        <div>避峰调度：EC CMD 118 (Energy Save Utility) · 校准寄存器：CMD 16=0x93 / CMD 121 Sub 28/29</div>
      </div>
    </details>
  </div>
</template>

<style scoped>
.power-chart {
  width: 100%;
  height: 155px;
  background: #0b0f16;
  border-radius: 8px;
  border: 1px solid var(--border-hairline);
}

.tech-fold {
  border: 1px solid var(--border-hairline);
  border-radius: var(--radius-md);
  background: var(--bg-surface);
  padding: 12px 14px;
}

.tech-fold summary {
  cursor: pointer;
  font-size: 12.5px;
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
