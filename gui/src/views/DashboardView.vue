<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import type { FullControlCenterState, SceneId, WriteVerifyResult } from '../api/ipc';
import {
  applyScene,
  ccApi,
  FAN_MODE_LABELS,
  formatError,
  GPU_MUX_LABELS,
  matchActiveScene,
  POWER_MODE_LABELS,
  SCENES,
} from '../api/ipc';

const props = defineProps<{ state: FullControlCenterState }>();
const emit = defineEmits<{
  (e: 'status', res: WriteVerifyResult): void;
  (e: 'refresh'): void;
  (e: 'dirty-change', dirty: boolean): void;
}>();

const busy = ref(false);
const applyingSceneId = ref<SceneId | null>(null);
const deviceBusy = ref(false);
const showRebootNotice = ref(false);
const draftBrightness = ref(props.state.devices.screen_brightness_pct);
const brightnessDragging = ref(false);

watch(
  () => props.state.devices.screen_brightness_pct,
  (v) => {
    if (!brightnessDragging.value) draftBrightness.value = v;
  },
);

interface PowerModeOption {
  id: number;
  key: FullControlCenterState['power_mode'];
  title: string;
  sub: string;
}

interface MuxModeOption {
  id: number;
  key: FullControlCenterState['gpu_mux_mode'];
  title: string;
  sub: string;
}

const POWER_MODES: readonly PowerModeOption[] = [
  { id: 1, key: 'power_saving', title: '省电模式', sub: '降低功耗与发热，适合离电延长续航' },
  { id: 0, key: 'quiet', title: '安静模式', sub: '限制风扇噪音，适合图书馆与日常办公' },
  { id: 3, key: 'entertainment', title: '娱乐均衡', sub: '兼顾性能释放与温控体验，适合日常使用' },
  { id: 2, key: 'performance', title: '性能模式', sub: '充分释放处理器与显卡算力，适合游戏渲染' },
];

const MUX_MODES: readonly MuxModeOption[] = [
  { id: 0, key: 'ms_hybrid', title: '混合输出', sub: '核显日常节能，独显按需加速渲染' },
  { id: 1, key: 'discrete', title: '独显直连', sub: '画面直接由独显输出，降低延迟提升游戏帧率' },
  { id: 2, key: 'integrated', title: '纯核显模式', sub: '关闭独显输出，获得更长离电续航（需机型支持）' },
];

const activeSceneId = computed<SceneId | null>(() => matchActiveScene(props.state));

const cpuTempClass = computed(() =>
  props.state.telemetry.cpu_temp_c >= 85
    ? 'hot'
    : props.state.telemetry.cpu_temp_c >= 70
      ? 'warm'
      : '',
);

const gpuTempClass = computed(() =>
  props.state.telemetry.gpu_temp_c >= 80
    ? 'hot'
    : props.state.telemetry.gpu_temp_c >= 68
      ? 'warm'
      : '',
);

const currentPowerModeLabel = computed(() => POWER_MODE_LABELS[props.state.power_mode]);
const currentFanModeLabel = computed(() => FAN_MODE_LABELS[props.state.fan.mode]);
const pendingMuxLabel = computed(() =>
  props.state.pending_gpu_mux_mode ? GPU_MUX_LABELS[props.state.pending_gpu_mux_mode] : null,
);

const backendModeLabel = computed(() =>
  props.state.capabilities.backend_mode === 'mock'
    ? '模拟后端（开发调试）'
    : props.state.capabilities.backend_mode,
);

async function selectScene(sceneId: SceneId) {
  if (busy.value || applyingSceneId.value !== null) return;
  applyingSceneId.value = sceneId;
  try {
    const res = await applyScene(sceneId, props.state);
    emit('status', res);
    emit('refresh');
  } catch (err: unknown) {
    emit('status', { ok: false, verified: false, message: `场景切换失败：${formatError(err)}` });
  } finally {
    applyingSceneId.value = null;
  }
}

async function selectPower(id: number) {
  if (busy.value || applyingSceneId.value !== null) return;
  busy.value = true;
  try {
    const res = await ccApi.setPowerMode(id);
    emit('status', res);
    emit('refresh');
  } catch (err: unknown) {
    emit('status', { ok: false, verified: false, message: formatError(err) });
  } finally {
    busy.value = false;
  }
}

async function selectMux(id: number) {
  if (busy.value || applyingSceneId.value !== null) return;
  busy.value = true;
  try {
    const res = await ccApi.setGpuMuxMode(id);
    emit('status', res);
    if (res.ok) showRebootNotice.value = true;
    emit('refresh');
  } catch (err: unknown) {
    emit('status', { ok: false, verified: false, message: formatError(err) });
  } finally {
    busy.value = false;
  }
}

async function toggleDevice(
  field: keyof FullControlCenterState['devices'],
  val: boolean | number,
) {
  if (deviceBusy.value) return;
  deviceBusy.value = true;
  const next: FullControlCenterState['devices'] = { ...props.state.devices, [field]: val };
  try {
    const res = await ccApi.setDeviceToggles(next);
    emit('status', res);
    emit('refresh');
  } catch (err: unknown) {
    emit('status', { ok: false, verified: false, message: formatError(err) });
  } finally {
    deviceBusy.value = false;
  }
}

function commitBrightness() {
  brightnessDragging.value = false;
  void toggleDevice('screen_brightness_pct', draftBrightness.value);
}
</script>

<template>
  <div class="stack">
    <!-- Safety Guard Alert -->
    <div v-if="state.capabilities.write_guard_active" class="callout warn">
      <strong>只读保护已启用：</strong>{{ state.capabilities.write_guard_reason }}
    </div>

    <!-- Top 4 One-Click Scene Cards -->
    <div class="stack" style="gap: 10px;">
      <div class="row-between">
        <div>
          <div class="card-title">一键场景</div>
          <div class="card-sub">自动联动性能模式、散热策略与离电刷新率，点击立即生效</div>
        </div>
        <span class="badge accent">
          {{ activeSceneId ? '已匹配当前状态' : '自定义组合' }}
        </span>
      </div>
      <div class="scene-grid">
        <button
          v-for="scene in SCENES"
          :key="scene.id"
          type="button"
          class="scene-card"
          :class="{ active: activeSceneId === scene.id }"
          :disabled="busy || applyingSceneId !== null"
          @click="selectScene(scene.id)"
        >
          <div class="scene-card-head">
            <span class="scene-card-title">{{ scene.title }}</span>
            <span v-if="applyingSceneId === scene.id" class="badge accent">
              <span class="spinner" style="width: 10px; height: 10px;"></span>
              切换中
            </span>
            <span v-else class="badge" :class="activeSceneId === scene.id ? 'accent' : ''">
              {{ activeSceneId === scene.id ? '当前' : scene.tag }}
            </span>
          </div>
          <div class="scene-card-desc">{{ scene.desc }}</div>
        </button>
      </div>
    </div>

    <!-- Real-time Telemetry Strip -->
    <div class="grid-4">
      <div class="card">
        <div class="row-between" style="margin-bottom: 6px;">
          <span class="card-sub">CPU 处理器</span>
          <span class="badge">{{ state.telemetry.cpu_freq_mhz }} MHz</span>
        </div>
        <div class="metric-val">{{ state.telemetry.cpu_temp_c.toFixed(1) }}<span class="metric-unit">°C</span></div>
        <div class="row-between" style="margin-top: 6px; font-size: 11.5px; color: var(--text-secondary);">
          <span>占用 {{ state.telemetry.cpu_usage_pct.toFixed(0) }}%</span>
          <span>{{ state.telemetry.cpu_power_w.toFixed(1) }} W</span>
        </div>
        <div class="metric-bar">
          <div
            class="metric-bar-fill"
            :class="cpuTempClass"
            :style="{ width: Math.min(100, state.telemetry.cpu_temp_c) + '%' }"
          ></div>
        </div>
      </div>

      <div class="card">
        <div class="row-between" style="margin-bottom: 6px;">
          <span class="card-sub">GPU 独立显卡</span>
          <span class="badge">{{ state.telemetry.gpu_core_mhz }} MHz</span>
        </div>
        <div class="metric-val">{{ state.telemetry.gpu_temp_c.toFixed(1) }}<span class="metric-unit">°C</span></div>
        <div class="row-between" style="margin-top: 6px; font-size: 11.5px; color: var(--text-secondary);">
          <span>占用 {{ state.telemetry.gpu_usage_pct.toFixed(0) }}%</span>
          <span>{{ state.telemetry.gpu_power_w.toFixed(1) }} W</span>
        </div>
        <div class="metric-bar">
          <div
            class="metric-bar-fill"
            :class="gpuTempClass"
            :style="{ width: Math.min(100, state.telemetry.gpu_temp_c) + '%' }"
          ></div>
        </div>
      </div>

      <div class="card">
        <div class="row-between" style="margin-bottom: 6px;">
          <span class="card-sub">双风扇散热</span>
          <span class="badge accent">{{ currentFanModeLabel }}</span>
        </div>
        <div class="metric-val">{{ state.telemetry.fan_cpu_rpm }}<span class="metric-unit">RPM</span></div>
        <div class="row-between" style="margin-top: 6px; font-size: 11.5px; color: var(--text-secondary);">
          <span>CPU {{ state.telemetry.fan_cpu_duty_pct }}%</span>
          <span>GPU {{ state.telemetry.fan_gpu1_rpm }} RPM ({{ state.telemetry.fan_gpu1_duty_pct }}%)</span>
        </div>
        <div class="metric-bar">
          <div class="metric-bar-fill" :style="{ width: state.telemetry.fan_cpu_duty_pct + '%' }"></div>
        </div>
      </div>

      <div class="card">
        <div class="row-between" style="margin-bottom: 6px;">
          <span class="card-sub">内存与供电</span>
          <span class="badge" :class="state.telemetry.ac_online ? 'ok' : 'warn'">
            {{ state.telemetry.ac_online ? '电源供电' : '电池 ' + state.telemetry.battery_pct + '%' }}
          </span>
        </div>
        <div class="metric-val">
          {{ (state.telemetry.ram_used_mb / 1024).toFixed(1) }}<span class="metric-unit">/ {{ (state.telemetry.ram_total_mb / 1024).toFixed(0) }} GB</span>
        </div>
        <div class="row-between" style="margin-top: 6px; font-size: 11.5px; color: var(--text-secondary);">
          <span>内存 {{ state.telemetry.ram_usage_pct.toFixed(0) }}%</span>
          <span>整机 ≈ {{ state.telemetry.total_system_power_w.toFixed(0) }} W</span>
        </div>
        <div class="metric-bar">
          <div class="metric-bar-fill ok" :style="{ width: state.telemetry.ram_usage_pct + '%' }"></div>
        </div>
      </div>
    </div>

    <!-- Performance Mode Selector -->
    <div class="card">
      <div class="card-header">
        <div>
          <div class="card-title">性能模式</div>
          <div class="card-sub">按当前任务手动切换整机功耗与调度档位</div>
        </div>
        <span class="badge accent">当前：{{ currentPowerModeLabel }}</span>
      </div>
      <div class="seg-group cols-4">
        <button
          v-for="pm in POWER_MODES"
          :key="pm.id"
          type="button"
          class="seg-btn"
          :class="{ active: state.power_mode === pm.key }"
          :disabled="busy || applyingSceneId !== null"
          @click="selectPower(pm.id)"
        >
          <span class="seg-btn-title">{{ pm.title }}</span>
          <span class="seg-btn-desc">{{ pm.sub }}</span>
        </button>
      </div>
    </div>

    <!-- GPU Output Mode + Quick Device Switches -->
    <div class="grid-2">
      <div class="card">
        <div class="card-header">
          <div>
            <div class="card-title">显卡输出模式</div>
            <div class="card-sub">切换画面输出通道，更改将在下次重启后生效</div>
          </div>
          <span v-if="pendingMuxLabel" class="badge warn">重启后切为{{ pendingMuxLabel }}</span>
        </div>
        <div class="stack" style="gap: 8px;">
          <button
            v-for="mx in MUX_MODES"
            :key="mx.id"
            type="button"
            class="seg-btn"
            :class="{ active: state.gpu_mux_mode === mx.key }"
            :disabled="busy || applyingSceneId !== null"
            @click="selectMux(mx.id)"
          >
            <span class="seg-btn-title">{{ mx.title }}</span>
            <span class="seg-btn-desc">{{ mx.sub }}</span>
          </button>
        </div>
        <div v-if="showRebootNotice || state.pending_gpu_mux_mode" class="callout warn" style="margin-top: 12px;">
          显卡输出模式已保存，不会强制重启。请保存手头工作后自行重启电脑以生效。
        </div>
      </div>

      <div class="card">
        <div class="card-header">
          <div>
            <div class="card-title">常用快捷开关</div>
            <div class="card-sub">调整屏幕亮度与常用硬件开关，操作立即生效</div>
          </div>
        </div>

        <div class="stack" style="gap: 12px;">
          <div class="row-between">
            <div>
              <div style="font-weight: 600;">屏幕亮度</div>
              <div class="card-sub">当前 {{ draftBrightness }}%，松手后生效</div>
            </div>
            <div style="width: 170px;">
              <input
                type="range"
                min="5"
                max="100"
                :disabled="deviceBusy"
                v-model.number="draftBrightness"
                @input="brightnessDragging = true"
                @change="commitBrightness"
              />
            </div>
          </div>

          <div class="row-between">
            <div>
              <div style="font-weight: 600;">禁用左 Win 键</div>
              <div class="card-sub">防止全屏游戏时误触切回桌面</div>
            </div>
            <button
              type="button"
              class="switch"
              :class="{ on: state.devices.left_win_key_disabled }"
              :disabled="deviceBusy"
              :aria-pressed="state.devices.left_win_key_disabled"
              @click="toggleDevice('left_win_key_disabled', !state.devices.left_win_key_disabled)"
            >
              <span class="switch-knob"></span>
            </button>
          </div>

          <div class="row-between">
            <div>
              <div style="font-weight: 600;">集成摄像头</div>
              <div class="card-sub">关闭时从硬件层断开摄像头供电，保护隐私</div>
            </div>
            <button
              type="button"
              class="switch"
              :class="{ on: state.devices.camera_enabled }"
              :disabled="deviceBusy"
              :aria-pressed="state.devices.camera_enabled"
              @click="toggleDevice('camera_enabled', !state.devices.camera_enabled)"
            >
              <span class="switch-knob"></span>
            </button>
          </div>

          <div class="row-between">
            <div>
              <div style="font-weight: 600;">飞行模式</div>
              <div class="card-sub">一键关闭或恢复无线网络与蓝牙</div>
            </div>
            <button
              type="button"
              class="switch"
              :class="{ on: state.devices.airplane_mode }"
              :disabled="deviceBusy"
              :aria-pressed="state.devices.airplane_mode"
              @click="toggleDevice('airplane_mode', !state.devices.airplane_mode)"
            >
              <span class="switch-knob"></span>
            </button>
          </div>

          <div class="row-between">
            <div>
              <div style="font-weight: 600;">触控板</div>
              <div class="card-sub">对应键盘快捷键 Fn + F1</div>
            </div>
            <button
              type="button"
              class="switch"
              :class="{ on: state.devices.touchpad_enabled }"
              :disabled="deviceBusy"
              :aria-pressed="state.devices.touchpad_enabled"
              @click="toggleDevice('touchpad_enabled', !state.devices.touchpad_enabled)"
            >
              <span class="switch-knob"></span>
            </button>
          </div>
        </div>
      </div>
    </div>

    <!-- Progressive Disclosure Hardware Info -->
    <details class="tech-fold">
      <summary>查看底层硬件详情</summary>
      <div class="tech-fold-body">
        <div class="tech-kv">
          <span class="tech-k">设备厂商</span>
          <span class="tech-v">{{ state.capabilities.dmi_vendor || '未知' }}</span>
        </div>
        <div class="tech-kv">
          <span class="tech-k">机型标识 (DMI)</span>
          <span class="tech-v">{{ state.capabilities.dmi_product || '未知' }}</span>
        </div>
        <div class="tech-kv">
          <span class="tech-k">主板型号</span>
          <span class="tech-v">{{ state.capabilities.dmi_board || '未知' }}</span>
        </div>
        <div class="tech-kv">
          <span class="tech-k">BIOS 版本</span>
          <span class="tech-v">{{ state.capabilities.dmi_bios_version || '未知' }}</span>
        </div>
        <div class="tech-kv">
          <span class="tech-k">处理器</span>
          <span class="tech-v">{{ state.capabilities.cpu_model || '未知' }}</span>
        </div>
        <div class="tech-kv">
          <span class="tech-k">显卡</span>
          <span class="tech-v">{{ state.capabilities.gpu_model || '未知' }}</span>
        </div>
        <div class="tech-kv">
          <span class="tech-k">控制后端</span>
          <span class="tech-v">{{ backendModeLabel }}</span>
        </div>
        <div class="tech-kv">
          <span class="tech-k">风扇数量 / 当前显卡输出</span>
          <span class="tech-v">{{ state.capabilities.fan_count }} 路 · {{ GPU_MUX_LABELS[state.gpu_mux_mode] }}</span>
        </div>
      </div>
    </details>
  </div>
</template>
