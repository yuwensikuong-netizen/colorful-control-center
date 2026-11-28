<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import type { CpuOcApplyRequest, FullControlCenterState, WriteVerifyResult } from '../api/ipc';
import { ccApi, clampInt, formatError, POWER_MODE_LABELS } from '../api/ipc';
import DarkSelect from '../components/DarkSelect.vue';
import type { DarkSelectOption } from '../components/DarkSelect.vue';
import UnsavedBar from '../components/UnsavedBar.vue';

const props = defineProps<{ state: FullControlCenterState }>();
const emit = defineEmits<{
  (e: 'status', res: WriteVerifyResult): void;
  (e: 'refresh'): void;
  (e: 'dirty-change', dirty: boolean): void;
}>();

const EPP_OPTIONS: readonly DarkSelectOption<string>[] = [
  { value: 'performance', label: '极致性能' },
  { value: 'balance_performance', label: '均衡偏性能' },
  { value: 'balance_power', label: '均衡偏省电' },
  { value: 'power', label: '极限续航' },
];

const activeSection = ref<'cpu' | 'gpu'>('cpu');
const applying = ref(false);
const fixingBoost = ref(false);

// CPU draft
const pl1 = ref(props.state.cpu_oc.pl1_w);
const pl2 = ref(props.state.cpu_oc.pl2_w);
const tau = ref(props.state.cpu_oc.tau_s);
const turbo = ref(props.state.cpu_oc.turbo_enabled);
const freqLimit = ref(props.state.cpu_oc.freq_limit_mhz);
const epp = ref(props.state.cpu_oc.epp_preference);
const coreMv = ref(props.state.cpu_oc.core_voltage_offset_mv);
const cacheMv = ref(props.state.cpu_oc.cache_voltage_offset_mv);
const igpuMv = ref(props.state.cpu_oc.igpu_voltage_offset_mv);

// GPU draft
const coreOffset = ref(props.state.gpu_oc.core_offset_mhz);
const vramOffset = ref(props.state.gpu_oc.vram_offset_mhz);

// Shared risk acknowledgment switch
const riskAck = ref(props.state.cpu_oc.risk_acknowledged || props.state.gpu_oc.risk_acknowledged);

const effectivePl1Max = computed(() => Math.min(props.state.cpu_oc.pl1_max_w, props.state.cpu_oc.pl2_max_w));
const showUndervoltCard = computed(
  () => props.state.cpu_oc.undervolt_supported || props.state.capabilities.backend_mode === 'mock'
);
const showUndervoltSection = computed(
  () => showUndervoltCard.value || Boolean(props.state.cpu_oc.undervolt_lock_reason)
);

const cpuDirty = computed(() => {
  const c = props.state.cpu_oc;
  return (
    pl1.value !== c.pl1_w ||
    pl2.value !== c.pl2_w ||
    tau.value !== c.tau_s ||
    turbo.value !== c.turbo_enabled ||
    freqLimit.value !== c.freq_limit_mhz ||
    epp.value !== c.epp_preference ||
    coreMv.value !== c.core_voltage_offset_mv ||
    cacheMv.value !== c.cache_voltage_offset_mv ||
    igpuMv.value !== c.igpu_voltage_offset_mv
  );
});

const gpuDirty = computed(() => {
  const g = props.state.gpu_oc;
  return coreOffset.value !== g.core_offset_mhz || vramOffset.value !== g.vram_offset_mhz;
});

const hasDirty = computed(() => cpuDirty.value || gpuDirty.value);

watch(
  hasDirty,
  (val) => {
    emit('dirty-change', val);
  },
  { immediate: true }
);

watch(
  () => props.state.cpu_oc,
  (c) => {
    if (!cpuDirty.value && !applying.value) {
      pl1.value = Math.min(c.pl1_w, effectivePl1Max.value);
      pl2.value = c.pl2_w;
      tau.value = c.tau_s;
      turbo.value = c.turbo_enabled;
      freqLimit.value = c.freq_limit_mhz;
      epp.value = c.epp_preference;
      coreMv.value = c.core_voltage_offset_mv;
      cacheMv.value = c.cache_voltage_offset_mv;
      igpuMv.value = c.igpu_voltage_offset_mv;
    }
  },
  { deep: true }
);

watch(
  () => props.state.gpu_oc,
  (g) => {
    if (!gpuDirty.value && !applying.value) {
      coreOffset.value = g.core_offset_mhz;
      vramOffset.value = g.vram_offset_mhz;
    }
  },
  { deep: true }
);

function onPl1Input() {
  if (pl1.value > effectivePl1Max.value) {
    pl1.value = effectivePl1Max.value;
  }
  if (pl1.value > pl2.value) {
    pl2.value = Math.min(props.state.cpu_oc.pl2_max_w, pl1.value);
  }
}

function onPl2Input() {
  if (pl2.value < pl1.value) {
    pl1.value = Math.max(props.state.cpu_oc.pl1_min_w, Math.min(pl2.value, effectivePl1Max.value));
  }
}

function loadSafeCpuDefaults() {
  pl1.value = Math.min(45, effectivePl1Max.value);
  pl2.value = Math.min(Math.max(pl1.value, 95), props.state.cpu_oc.pl2_max_w);
  tau.value = 28;
  turbo.value = true;
  freqLimit.value = props.state.cpu_oc.freq_max_mhz;
  epp.value = 'balance_performance';
  coreMv.value = 0;
  cacheMv.value = 0;
  igpuMv.value = 0;
}

function loadZeroGpuDefaults() {
  coreOffset.value = 0;
  vramOffset.value = 0;
}

function handleRevert() {
  const c = props.state.cpu_oc;
  pl1.value = c.pl1_w;
  pl2.value = c.pl2_w;
  tau.value = c.tau_s;
  turbo.value = c.turbo_enabled;
  freqLimit.value = c.freq_limit_mhz;
  epp.value = c.epp_preference;
  coreMv.value = c.core_voltage_offset_mv;
  cacheMv.value = c.cache_voltage_offset_mv;
  igpuMv.value = c.igpu_voltage_offset_mv;

  const g = props.state.gpu_oc;
  coreOffset.value = g.core_offset_mhz;
  vramOffset.value = g.vram_offset_mhz;
  riskAck.value = c.risk_acknowledged || g.risk_acknowledged;
}

function buildCpuOcPayload(): CpuOcApplyRequest {
  const c = props.state.cpu_oc;
  const safePl1 = clampInt(pl1.value, c.pl1_min_w, effectivePl1Max.value, c.pl1_w);
  const safePl2 = Math.max(safePl1, clampInt(pl2.value, c.pl2_min_w, c.pl2_max_w, c.pl2_w));
  pl1.value = safePl1;
  pl2.value = safePl2;
  tau.value = clampInt(tau.value, 1, 96, c.tau_s);
  freqLimit.value = clampInt(freqLimit.value, c.freq_min_mhz, c.freq_max_mhz, c.freq_limit_mhz);
  coreMv.value = clampInt(coreMv.value, c.voltage_offset_min_mv, c.voltage_offset_max_mv, c.core_voltage_offset_mv);
  cacheMv.value = clampInt(cacheMv.value, c.voltage_offset_min_mv, c.voltage_offset_max_mv, c.cache_voltage_offset_mv);
  igpuMv.value = clampInt(igpuMv.value, c.voltage_offset_min_mv, c.voltage_offset_max_mv, c.igpu_voltage_offset_mv);
  return {
    pl1_w: safePl1,
    pl2_w: safePl2,
    tau_s: tau.value,
    turbo_enabled: turbo.value,
    freq_limit_mhz: freqLimit.value,
    epp_preference: epp.value,
    core_voltage_offset_mv: coreMv.value,
    cache_voltage_offset_mv: cacheMv.value,
    igpu_voltage_offset_mv: igpuMv.value,
    risk_acknowledged: riskAck.value,
  };
}

function clampGpuOffsets(): { core: number; vram: number } {
  const g = props.state.gpu_oc;
  coreOffset.value = clampInt(coreOffset.value, g.core_offset_min_mhz, g.core_offset_max_mhz, g.core_offset_mhz);
  vramOffset.value = clampInt(vramOffset.value, g.vram_offset_min_mhz, g.vram_offset_max_mhz, g.vram_offset_mhz);
  return { core: coreOffset.value, vram: vramOffset.value };
}

async function applyCpu() {
  if (!riskAck.value) {
    emit('status', { ok: false, verified: false, message: '请先开启「我了解风险」开关后再应用调校参数' });
    return;
  }
  applying.value = true;
  try {
    const res = await ccApi.applyCpuOc(buildCpuOcPayload());
    emit('status', res);
    emit('refresh');
  } catch (err: unknown) {
    emit('status', { ok: false, verified: false, message: formatError(err) });
  } finally {
    applying.value = false;
  }
}

async function applyGpu() {
  if (!riskAck.value) {
    emit('status', { ok: false, verified: false, message: '请先开启「我了解风险」开关后再应用调校参数' });
    return;
  }
  applying.value = true;
  try {
    const { core, vram } = clampGpuOffsets();
    const res = await ccApi.applyGpuOc(core, vram, riskAck.value);
    emit('status', res);
    emit('refresh');
  } catch (err: unknown) {
    emit('status', { ok: false, verified: false, message: formatError(err) });
  } finally {
    applying.value = false;
  }
}

async function handleApplyAllDirty(): Promise<boolean> {
  if (!riskAck.value) {
    emit('status', { ok: false, verified: false, message: '请先开启「我了解风险」开关后再应用调校参数' });
    return false;
  }
  applying.value = true;
  try {
    let lastRes: WriteVerifyResult | null = null;
    if (cpuDirty.value) {
      const res = await ccApi.applyCpuOc(buildCpuOcPayload());
      lastRes = res;
      if (!res.ok) {
        emit('status', res);
        emit('refresh');
        return false;
      }
    }
    if (gpuDirty.value && props.state.gpu_oc.oc_supported) {
      const { core, vram } = clampGpuOffsets();
      const res = await ccApi.applyGpuOc(core, vram, riskAck.value);
      lastRes = res;
      if (!res.ok) {
        emit('status', res);
        emit('refresh');
        return false;
      }
    }
    if (lastRes) emit('status', lastRes);
    emit('refresh');
    return true;
  } catch (err: unknown) {
    emit('status', { ok: false, verified: false, message: formatError(err) });
    return false;
  } finally {
    applying.value = false;
  }
}

async function fixPowerd() {
  if (fixingBoost.value) return;
  fixingBoost.value = true;
  try {
    const res = await ccApi.fixGpuDynamicBoost();
    emit('status', res);
    emit('refresh');
  } catch (err: unknown) {
    emit('status', { ok: false, verified: false, message: formatError(err) });
  } finally {
    fixingBoost.value = false;
  }
}

defineExpose({
  saveDirty: handleApplyAllDirty,
});
</script>

<template>
  <div class="stack" :style="{ paddingBottom: hasDirty ? '72px' : '0' }">
    <!-- Top Section Segmented Switch -->
    <div class="seg-group cols-2">
      <button class="seg-btn" :class="{ active: activeSection === 'cpu' }" @click="activeSection = 'cpu'">
        <span class="seg-btn-title">CPU 功耗墙</span>
        <span class="seg-btn-desc">功耗上限、睿频加速与能效调度</span>
      </button>
      <button class="seg-btn" :class="{ active: activeSection === 'gpu' }" @click="activeSection = 'gpu'">
        <span class="seg-btn-title">显卡超频</span>
        <span class="seg-btn-desc">核心/显存偏移与满血功耗诊断</span>
      </button>
    </div>

    <!-- Unified Risk Acknowledgment Switch -->
    <div class="callout warn row-between">
      <div>
        <strong>硬件调校风险提示：</strong>
        过高的功耗墙、降压或超频偏移可能导致系统卡顿、花屏或异常重启；重启后不会强制注入不稳定参数。
      </div>
      <div class="row" style="flex-shrink: 0;">
        <span style="font-weight: 600;">我了解风险</span>
        <div class="switch" :class="{ on: riskAck }" @click="riskAck = !riskAck">
          <div class="switch-knob"></div>
        </div>
      </div>
    </div>

    <!-- ==================== CPU Section ==================== -->
    <template v-if="activeSection === 'cpu'">
      <div :class="showUndervoltSection ? 'grid-2' : 'stack'">
        <!-- CPU Power Limits & Frequency & EPP -->
        <div class="card stack">
          <div class="card-header">
            <div>
              <div class="card-title">CPU 功耗墙与能效调校</div>
              <div class="card-sub">{{ state.cpu_oc.model_name }} · {{ state.cpu_oc.cores }} 核 {{ state.cpu_oc.threads }} 线程</div>
            </div>
            <span class="badge" :class="state.cpu_oc.rapl_writable ? 'ok' : 'warn'">
              {{ state.cpu_oc.rapl_writable ? '可调节' : '只读限制' }}
            </span>
          </div>

          <div>
            <div class="row-between" style="margin-bottom: 6px;">
              <span>长时功耗上限 (PL1)</span>
              <span class="badge accent">{{ pl1 }} W</span>
            </div>
            <input
              type="range"
              :min="state.cpu_oc.pl1_min_w"
              :max="effectivePl1Max"
              v-model.number="pl1"
              @input="onPl1Input"
            />
          </div>

          <div>
            <div class="row-between" style="margin-bottom: 6px;">
              <span>短时爆发功耗上限 (PL2)</span>
              <span class="badge accent">{{ pl2 }} W</span>
            </div>
            <input
              type="range"
              :min="state.cpu_oc.pl2_min_w"
              :max="state.cpu_oc.pl2_max_w"
              v-model.number="pl2"
              @input="onPl2Input"
            />
          </div>

          <div>
            <div class="row-between" style="margin-bottom: 6px;">
              <span>爆发持续时间 (Tau)</span>
              <span class="badge">{{ tau }} 秒</span>
            </div>
            <input type="range" min="1" max="96" v-model.number="tau" />
          </div>

          <div class="row-between" style="padding-top: 8px; border-top: 1px solid var(--border-hairline);">
            <span>开启处理器睿频动态加速</span>
            <div class="switch" :class="{ on: turbo }" @click="turbo = !turbo">
              <div class="switch-knob"></div>
            </div>
          </div>

          <div>
            <div class="row-between" style="margin-bottom: 6px;">
              <span>最高主频上限</span>
              <span class="badge">{{ freqLimit }} MHz</span>
            </div>
            <input type="range" :min="state.cpu_oc.freq_min_mhz" :max="state.cpu_oc.freq_max_mhz" step="100" v-model.number="freqLimit" />
          </div>

          <div class="row-between">
            <span>能效调度倾向 (EPP)</span>
            <DarkSelect v-model="epp" :options="EPP_OPTIONS" />
          </div>

          <div class="row-between" style="padding-top: 10px; border-top: 1px solid var(--border-hairline);">
            <button class="btn" :disabled="applying" @click="loadSafeCpuDefaults">恢复推荐默认 (45W / 95W)</button>
            <button class="btn primary" :disabled="!riskAck || applying || !cpuDirty" @click="applyCpu">
              {{ applying ? '应用中...' : '应用 CPU 设置' }}
            </button>
          </div>
        </div>

        <!-- CPU Voltage Offset (Only shown if supported or mock; locked reason card otherwise) -->
        <div v-if="showUndervoltCard" class="card stack">
          <div class="card-header">
            <div>
              <div class="card-title">CPU 电压偏移（降压控温）</div>
              <div class="card-sub">支持核心 / 缓存 / 核显三路独立调节</div>
            </div>
            <span class="badge ok">已解锁</span>
          </div>

          <div>
            <div class="row-between" style="margin-bottom: 6px;">
              <span>核心电压偏移</span>
              <span class="badge">{{ coreMv }} mV</span>
            </div>
            <input
              type="range"
              :min="state.cpu_oc.voltage_offset_min_mv"
              :max="state.cpu_oc.voltage_offset_max_mv"
              step="5"
              v-model.number="coreMv"
            />
          </div>

          <div>
            <div class="row-between" style="margin-bottom: 6px;">
              <span>缓存电压偏移</span>
              <span class="badge">{{ cacheMv }} mV</span>
            </div>
            <input
              type="range"
              :min="state.cpu_oc.voltage_offset_min_mv"
              :max="state.cpu_oc.voltage_offset_max_mv"
              step="5"
              v-model.number="cacheMv"
            />
          </div>

          <div>
            <div class="row-between" style="margin-bottom: 6px;">
              <span>核显电压偏移</span>
              <span class="badge">{{ igpuMv }} mV</span>
            </div>
            <input
              type="range"
              :min="state.cpu_oc.voltage_offset_min_mv"
              :max="state.cpu_oc.voltage_offset_max_mv"
              step="5"
              v-model.number="igpuMv"
            />
          </div>
        </div>

        <div v-else-if="state.cpu_oc.undervolt_lock_reason" class="card stack">
          <div class="card-header">
            <div>
              <div class="card-title">CPU 电压偏移（降压控温）</div>
              <div class="card-sub">当前固件已锁定电压偏移接口</div>
            </div>
            <span class="badge warn">已锁定</span>
          </div>
          <div class="callout warn">
            <strong>硬件限制说明：</strong>{{ state.cpu_oc.undervolt_lock_reason }}
          </div>
          <div class="card-sub">
            仍可通过左侧功耗墙（PL1 / PL2）、主频上限与能效调度倾向（EPP）调节性能释放与温度表现。
          </div>
        </div>
      </div>
    </template>

    <!-- ==================== GPU Section ==================== -->
    <template v-else>
      <!-- GPU Live Telemetry Strip -->
      <div class="grid-4">
        <div class="card">
          <div class="card-sub">显卡核心频率 ({{ state.gpu_oc.pstate }})</div>
          <div class="metric-val" style="margin-top: 6px;">
            {{ state.gpu_oc.core_clock_mhz }}<span class="metric-unit">MHz</span>
          </div>
          <div class="card-sub" style="margin-top: 4px;">加速基准 {{ state.gpu_oc.boost_clock_mhz }} MHz</div>
        </div>
        <div class="card">
          <div class="card-sub">显存频率与占用</div>
          <div class="metric-val" style="margin-top: 6px;">
            {{ state.gpu_oc.vram_clock_mhz }}<span class="metric-unit">MHz</span>
          </div>
          <div class="card-sub" style="margin-top: 4px;">
            已用 {{ state.telemetry.gpu_vram_used_mb }} / {{ state.telemetry.gpu_vram_total_mb }} MB
          </div>
        </div>
        <div class="card">
          <div class="card-sub">核心温度与负载</div>
          <div class="metric-val" style="margin-top: 6px;">
            {{ state.gpu_oc.temp_c }}<span class="metric-unit">°C</span>
          </div>
          <div class="card-sub" style="margin-top: 4px;">
            占用 {{ state.gpu_oc.util_pct }}% · 温控上限 {{ state.gpu_oc.max_temp_c }}°C
          </div>
        </div>
        <div class="card">
          <div class="card-sub">实时功耗与功耗墙</div>
          <div class="metric-val" style="margin-top: 6px;">
            {{ state.gpu_oc.power_w.toFixed(1) }}<span class="metric-unit">W</span>
          </div>
          <div class="card-sub" style="margin-top: 4px;">
            当前上限 {{ state.gpu_oc.current_power_limit_w }}W（默认 {{ state.gpu_oc.default_power_limit_w }}W<template v-if="state.gpu_oc.max_power_limit_w > 0"> · 最大 {{ state.gpu_oc.max_power_limit_w }}W</template>）
          </div>
        </div>
      </div>

      <div :class="state.gpu_oc.dynamic_boost_supported ? 'grid-2' : 'stack'">
        <!-- Core & VRAM Offset -->
        <div class="card stack">
          <div class="card-header">
            <div>
              <div class="card-title">独立显卡频率偏移</div>
              <div class="card-sub">{{ state.gpu_oc.gpu_name || '未检测到独显' }} · 驱动 {{ state.gpu_oc.driver_version || '未知' }}</div>
            </div>
            <span class="badge" :class="state.gpu_oc.oc_supported ? 'ok' : 'warn'">
              {{ state.gpu_oc.oc_supported ? '支持超频' : '暂不支持' }}
            </span>
          </div>

          <div v-if="!state.gpu_oc.oc_supported" class="callout">
            {{ state.gpu_oc.dynamic_boost_supported
              ? '当前显卡驱动或后端暂未开放频率偏移接口，仍可使用右侧的满血功耗诊断工具。'
              : '当前显卡驱动或后端暂未开放频率偏移接口。' }}
          </div>

          <div>
            <div class="row-between" style="margin-bottom: 6px;">
              <span>核心频率偏移</span>
              <span class="badge accent">{{ coreOffset >= 0 ? '+' : '' }}{{ coreOffset }} MHz</span>
            </div>
            <input
              type="range"
              :min="state.gpu_oc.core_offset_min_mhz"
              :max="state.gpu_oc.core_offset_max_mhz"
              step="5"
              v-model.number="coreOffset"
              :disabled="!state.gpu_oc.oc_supported"
            />
          </div>

          <div>
            <div class="row-between" style="margin-bottom: 6px;">
              <span>显存频率偏移</span>
              <span class="badge accent">{{ vramOffset >= 0 ? '+' : '' }}{{ vramOffset }} MHz</span>
            </div>
            <input
              type="range"
              :min="state.gpu_oc.vram_offset_min_mhz"
              :max="state.gpu_oc.vram_offset_max_mhz"
              step="25"
              v-model.number="vramOffset"
              :disabled="!state.gpu_oc.oc_supported"
            />
          </div>

          <div class="row-between" style="margin-top: auto; padding-top: 12px; border-top: 1px solid var(--border-hairline);">
            <button class="btn" :disabled="applying" @click="loadZeroGpuDefaults">归零默认 (0 / 0 MHz)</button>
            <button class="btn primary" :disabled="!riskAck || applying || !state.gpu_oc.oc_supported || !gpuDirty" @click="applyGpu">
              {{ applying ? '应用中...' : '应用显卡超频' }}
            </button>
          </div>
        </div>

        <!-- Dynamic Boost Diagnosis & Fix -->
        <div v-if="state.gpu_oc.dynamic_boost_supported" class="card stack">
          <div class="card-header">
            <div>
              <div class="card-title">Dynamic Boost 满血功耗诊断</div>
              <div class="card-sub">独显达到满血功耗上限需系统功耗调度服务与性能模式协同</div>
            </div>
          </div>

          <div class="stack" style="gap: 9px;">
            <div class="row-between diag-item">
              <span>系统权限策略配置</span>
              <span class="badge" :class="state.gpu_oc.nvidia_dbus_installed ? 'ok' : 'danger'">
                {{ state.gpu_oc.nvidia_dbus_installed ? '已就绪' : '缺失' }}
              </span>
            </div>

            <div class="row-between diag-item">
              <span>动态功耗调度服务</span>
              <span class="badge" :class="state.gpu_oc.nvidia_powerd_active ? 'ok' : 'warn'">
                {{ state.gpu_oc.nvidia_powerd_active ? '运行中' : '未运行' }}
              </span>
            </div>

            <div class="row-between diag-item">
              <span>当前性能模式（满血需性能模式）</span>
              <span class="badge" :class="state.power_mode === 'performance' ? 'ok' : 'accent'">
                {{ POWER_MODE_LABELS[state.power_mode] }}
              </span>
            </div>
          </div>

          <div class="row-between" style="margin-top: auto; padding-top: 12px;">
            <span class="card-sub">若功耗被锁定在基础上限，可点击一键修复调度策略</span>
            <button class="btn primary" style="flex-shrink: 0; white-space: nowrap;" :disabled="fixingBoost" @click="fixPowerd">
              {{ fixingBoost ? '修复中...' : '一键修复 Dynamic Boost' }}
            </button>
          </div>
        </div>
      </div>
    </template>

    <details class="tech-fold">
      <summary>查看底层硬件详情</summary>
      <div class="tech-fold-body">
        <div>CPU 底层接口：Intel RAPL (PL1={{ state.cpu_oc.pl1_w }}W, PL2={{ state.cpu_oc.pl2_w }}W) · sysfs scaling_max_freq & EPP ({{ state.cpu_oc.epp_preference }})</div>
        <div>CPU 降压状态：MSR 0x150 OC Mailbox · {{ state.cpu_oc.undervolt_supported ? '已解锁' : state.cpu_oc.undervolt_lock_reason }}</div>
        <div>GPU 底层接口：{{ state.gpu_oc.oc_backend }} (NVML VF Offset) · VBIOS {{ state.gpu_oc.vbios_version }} · /etc/dbus-1/system.d/nvidia-dbus.conf & nvidia-powerd.service</div>
      </div>
    </details>

    <UnsavedBar :visible="hasDirty" :loading="applying" @apply="handleApplyAllDirty" @revert="handleRevert" />
  </div>
</template>

<style scoped>
.diag-item {
  padding: 9px 12px;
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
