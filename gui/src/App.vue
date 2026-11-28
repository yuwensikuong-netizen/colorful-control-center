<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from 'vue';
import type {
  FullControlCenterState,
  OsdEvent,
  ToastItem,
  ToastKind,
  WriteVerifyResult,
} from './api/ipc';
import { ccApi, formatError, SKIN_PALETTE } from './api/ipc';

import ConfirmDialog from './components/ConfirmDialog.vue';
import StatusToast from './components/StatusToast.vue';
import BatteryEnergyView from './views/BatteryEnergyView.vue';
import DashboardView from './views/DashboardView.vue';
import FanControlView from './views/FanControlView.vue';
import HotkeysMacroView from './views/HotkeysMacroView.vue';
import KeyboardLedView from './views/KeyboardLedView.vue';
import PerformanceTuningView from './views/PerformanceTuningView.vue';

type TabKey = 'dashboard' | 'fan' | 'led' | 'battery' | 'tuning' | 'hotkeys';

type ConnectionState =
  | { status: 'connecting' }
  | { status: 'ready'; state: FullControlCenterState }
  | { status: 'disconnected'; error: string };

interface NavItem {
  key: TabKey;
  label: string;
  sub: string;
}

const NAV_ITEMS: readonly NavItem[] = [
  { key: 'dashboard', label: '总控与场景', sub: '一键场景与实时监控' },
  { key: 'fan', label: '风扇散热', sub: '散热模式与温控曲线' },
  { key: 'led', label: '键盘灯光', sub: '背光灯效与色彩预设' },
  { key: 'battery', label: '电池与续航', sub: '电池健康、限充与刷新率' },
  { key: 'tuning', label: 'CPU & GPU 超频', sub: '功耗墙与显卡频率调校' },
  { key: 'hotkeys', label: '热键与改键宏', sub: '快捷键提示、改键与宏' },
];

const TAB_TITLE_MAP: Record<TabKey, string> = {
  dashboard: '总控与场景',
  fan: '风扇散热',
  led: '键盘灯光',
  battery: '电池与续航',
  tuning: 'CPU & GPU 超频',
  hotkeys: '热键与改键宏',
};

const TOAST_DURATION_MS: Record<ToastKind, number> = {
  ok: 3200,
  warn: 4500,
  err: 6500,
};

interface DirtySaveableView {
  saveDirty: () => Promise<boolean>;
}

const activeTab = ref<TabKey>('dashboard');
const conn = ref<ConnectionState>({ status: 'connecting' });
const refreshing = ref(false);
const statusText = ref('正在连接后台控制服务...');
const statusKind = ref<ToastKind>('ok');
const activeOsd = ref<OsdEvent | null>(null);

const toasts = ref<ToastItem[]>([]);
const currentPageDirty = ref(false);
const pendingTab = ref<TabKey | null>(null);
const savingBeforeLeave = ref(false);
const activeViewRef = ref<DirtySaveableView | null>(null);

const canSaveCurrentView = computed(
  () => typeof activeViewRef.value?.saveDirty === 'function',
);

let nextToastId = 1;
let pollTimer: number | null = null;
let pollInFlight = false;
let consecutivePollFailures = 0;
let osdTimer: number | null = null;
let unlistenOsd: (() => void) | null = null;
let unlistenStateChanged: (() => void) | null = null;
let pendingRefresh = false;
const toastTimers = new Map<number, number>();

const readyState = computed<FullControlCenterState | null>(() =>
  conn.value.status === 'ready' ? conn.value.state : null,
);

const connectionBadgeLabel = computed(() => {
  if (conn.value.status === 'connecting') return '连接中';
  if (conn.value.status === 'disconnected') return '未连接';
  return conn.value.state.capabilities.backend_mode === 'mock' ? '模拟模式' : '已连接';
});

function applySkin(idx: number) {
  const sw = SKIN_PALETTE.find((s) => s.idx === idx) ?? SKIN_PALETTE[0];
  document.documentElement.style.setProperty('--accent', sw.hex);
  document.documentElement.style.setProperty('--accent-rgb', sw.rgb);
}

function dismissToast(id: number) {
  const timer = toastTimers.get(id);
  if (timer !== undefined) {
    window.clearTimeout(timer);
    toastTimers.delete(id);
  }
  toasts.value = toasts.value.filter((item) => item.id !== id);
}

function pushToast(kind: ToastKind, message: string, detail?: string) {
  const id = nextToastId++;
  const next: ToastItem = detail ? { id, kind, message, detail } : { id, kind, message };
  // De-duplicate identical toasts so rapid clicks never stack a wall of notifications
  for (const dup of toasts.value.filter((t) => t.kind === kind && t.message === message)) {
    dismissToast(dup.id);
  }
  const keep = toasts.value.slice(-1);
  for (const old of toasts.value) {
    if (!keep.includes(old)) dismissToast(old.id);
  }
  toasts.value = [...keep, next];

  const timer = window.setTimeout(() => {
    dismissToast(id);
  }, TOAST_DURATION_MS[kind]);
  toastTimers.set(id, timer);
}

async function selectSkin(idx: number) {
  applySkin(idx);
  if (conn.value.status !== 'ready') return;
  conn.value.state.skin_color_idx = idx;
  try {
    await ccApi.setUiPreferences(idx, conn.value.state.language);
  } catch (err: unknown) {
    pushToast('err', `保存主题配色失败：${formatError(err)}`);
  }
}

function handleStatus(res: WriteVerifyResult, options?: { silentToast?: boolean }) {
  const kind: ToastKind = !res.ok ? 'err' : res.verified ? 'ok' : 'warn';
  statusText.value = res.message;
  statusKind.value = kind;
  if (options?.silentToast && kind === 'ok') return;
  pushToast(kind, res.message);
}

function handleDirtyChange(dirty: boolean) {
  currentPageDirty.value = dirty;
}

function requestSwitchTab(target: TabKey) {
  if (conn.value.status !== 'ready') return;
  if (target === activeTab.value) return;
  if (currentPageDirty.value) {
    pendingTab.value = target;
    return;
  }
  activeTab.value = target;
}

async function saveAndLeavePage() {
  if (savingBeforeLeave.value) return;
  const target = pendingTab.value;
  const saveFn = activeViewRef.value?.saveDirty;
  if (!saveFn) {
    pushToast('warn', '当前页面不支持快捷保存，请先在页面内保存或选择放弃修改');
    pendingTab.value = null;
    return;
  }
  savingBeforeLeave.value = true;
  try {
    const saved = await saveFn();
    if (saved) {
      pendingTab.value = null;
      currentPageDirty.value = false;
      if (target) {
        activeTab.value = target;
      }
    } else {
      pendingTab.value = null;
    }
  } catch (err: unknown) {
    pushToast('err', `保存修改失败：${formatError(err)}`);
    pendingTab.value = null;
  } finally {
    savingBeforeLeave.value = false;
  }
}

function confirmLeavePage() {
  if (savingBeforeLeave.value) return;
  const target = pendingTab.value;
  pendingTab.value = null;
  currentPageDirty.value = false;
  if (target) {
    activeTab.value = target;
  }
}

function cancelLeavePage() {
  if (savingBeforeLeave.value) return;
  pendingTab.value = null;
}

function showOsd(ev: OsdEvent) {
  if (readyState.value && !readyState.value.fn_osd.osd_enabled) return;
  activeOsd.value = ev;
  if (osdTimer !== null) window.clearTimeout(osdTimer);
  const dur = readyState.value?.fn_osd.osd_duration_ms || 1800;
  osdTimer = window.setTimeout(() => {
    activeOsd.value = null;
  }, dur);
}

async function refreshFull() {
  if (refreshing.value) {
    pendingRefresh = true;
    return;
  }
  refreshing.value = true;
  try {
    const s = await ccApi.getFullState();
    const wasDisconnected = conn.value.status === 'disconnected';
    conn.value = { status: 'ready', state: s };
    consecutivePollFailures = 0;
    applySkin(s.skin_color_idx);
    if (wasDisconnected) {
      const msg = '已重新连接后台控制服务';
      statusText.value = msg;
      statusKind.value = 'ok';
      pushToast('ok', msg);
    } else if (statusText.value === '正在连接后台控制服务...') {
      statusText.value =
        s.capabilities.backend_mode === 'mock'
          ? '当前处于模拟模式，界面操作不会写入真实硬件'
          : `控制服务运行正常 · ${s.capabilities.dmi_product}`;
      statusKind.value = s.capabilities.backend_mode === 'mock' ? 'warn' : 'ok';
    }
  } catch (err: unknown) {
    pendingRefresh = false;
    const reason = formatError(err);
    conn.value = { status: 'disconnected', error: reason };
    currentPageDirty.value = false;
    pendingTab.value = null;
    statusText.value = '无法连接后台控制服务';
    statusKind.value = 'err';
    pushToast('err', '后台控制服务连接失败', reason);
  } finally {
    refreshing.value = false;
    if (pendingRefresh) {
      pendingRefresh = false;
      void refreshFull();
    }
  }
}

let reconnectProbing = false;
let lastReconnectProbeAt = 0;

/** Quiet background retry while disconnected (e.g. a --minimized autostart that beat the daemon at login). */
async function tryAutoReconnect() {
  const now = Date.now();
  if (reconnectProbing || refreshing.value || now - lastReconnectProbeAt < 5000) return;
  lastReconnectProbeAt = now;
  reconnectProbing = true;
  try {
    await ccApi.getTelemetry();
    void refreshFull();
  } catch {
    /* daemon still unavailable; keep waiting without toasts */
  } finally {
    reconnectProbing = false;
  }
}

async function pollTelemetry() {
  if (conn.value.status === 'disconnected') {
    void tryAutoReconnect();
    return;
  }
  if (pollInFlight || conn.value.status !== 'ready') return;
  pollInFlight = true;
  try {
    const telemetry = await ccApi.getTelemetry();
    if (conn.value.status === 'ready') {
      conn.value.state.telemetry = telemetry;
    }
    consecutivePollFailures = 0;
  } catch (err: unknown) {
    consecutivePollFailures += 1;
    if (consecutivePollFailures >= 3) {
      const reason = formatError(err);
      conn.value = { status: 'disconnected', error: reason };
      currentPageDirty.value = false;
      pendingTab.value = null;
      statusText.value = '后台控制服务已断开';
      statusKind.value = 'err';
      pushToast('err', '后台控制服务连接中断，请检查服务后重试');
    }
  } finally {
    pollInFlight = false;
  }
}

onMounted(async () => {
  await refreshFull();
  pollTimer = window.setInterval(pollTelemetry, 1500);
  try {
    unlistenOsd = await ccApi.onOsdEvent((ev) => showOsd(ev));
    unlistenStateChanged = await ccApi.onStateChanged(() => {
      void refreshFull();
    });
  } catch {
    /* running outside Tauri */
  }
});

onUnmounted(() => {
  if (pollTimer !== null) window.clearInterval(pollTimer);
  if (osdTimer !== null) window.clearTimeout(osdTimer);
  if (unlistenOsd) unlistenOsd();
  if (unlistenStateChanged) unlistenStateChanged();
  for (const timer of toastTimers.values()) {
    window.clearTimeout(timer);
  }
  toastTimers.clear();
});
</script>

<template>
  <div class="cc-shell">
    <!-- Left Navigation Rail -->
    <aside class="cc-sidebar">
      <div class="cc-brand">
        <div class="cc-brand-mark">
          <svg
            viewBox="0 0 24 24"
            width="20"
            height="20"
            fill="none"
            stroke="var(--accent)"
            stroke-width="2.4"
            stroke-linecap="round"
          >
            <path d="M18.36 6.64a9 9 0 1 0 0 10.72" />
            <circle cx="12" cy="12" r="2.2" fill="var(--text-primary)" stroke="none" />
          </svg>
        </div>
        <div>
          <div class="cc-brand-title">七彩虹控制中心</div>
          <div class="cc-brand-sub">Linux v1.2.0</div>
        </div>
      </div>

      <nav class="cc-nav-list" aria-label="主导航">
        <button
          v-for="item in NAV_ITEMS"
          :key="item.key"
          type="button"
          class="cc-nav-btn"
          :class="{ active: activeTab === item.key }"
          :disabled="conn.status !== 'ready'"
          @click="requestSwitchTab(item.key)"
        >
          <svg
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            stroke-width="2"
            stroke-linecap="round"
            stroke-linejoin="round"
          >
            <template v-if="item.key === 'dashboard'">
              <rect x="3" y="3" width="7" height="7" />
              <rect x="14" y="3" width="7" height="7" />
              <rect x="14" y="14" width="7" height="7" />
              <rect x="3" y="14" width="7" height="7" />
            </template>
            <template v-else-if="item.key === 'fan'">
              <circle cx="12" cy="12" r="9" />
              <path d="M12 12L17 7M12 12L7 7M12 12L7 17M12 12L17 17" />
            </template>
            <template v-else-if="item.key === 'led'">
              <rect x="2" y="6" width="20" height="12" rx="2" />
              <path d="M6 10h2M11 10h2M16 10h2M8 14h8" />
            </template>
            <template v-else-if="item.key === 'battery'">
              <rect x="2" y="7" width="18" height="10" rx="2" />
              <line x1="22" y1="11" x2="22" y2="13" />
              <polyline points="11 9 9 12 13 12 11 15" />
            </template>
            <template v-else-if="item.key === 'tuning'">
              <rect x="6" y="6" width="12" height="12" rx="2" />
              <path d="M9 2v4M15 2v4M9 18v4M15 18v4M2 9h4M2 15h4M18 9h4M18 15h4" />
            </template>
            <template v-else-if="item.key === 'hotkeys'">
              <path d="M4 6h16M4 12h10M4 18h6" />
              <circle cx="18" cy="16" r="3" />
            </template>
          </svg>
          <div class="cc-nav-text">
            <div class="cc-nav-title-row">
              <span class="cc-nav-title">{{ item.label }}</span>
              <span
                v-if="activeTab === item.key && currentPageDirty"
                class="nav-dirty-dot"
                title="当前页有未保存修改"
              ></span>
            </div>
            <span class="cc-nav-sub">{{ item.sub }}</span>
          </div>
        </button>
      </nav>

      <!-- 10-Color Accent Switcher -->
      <div class="cc-sidebar-footer">
        <div class="card-sub">主题配色</div>
        <div class="skin-row">
          <button
            v-for="sw in SKIN_PALETTE"
            :key="sw.idx"
            type="button"
            class="skin-dot"
            :class="{ active: (readyState?.skin_color_idx || 1) === sw.idx }"
            :style="{ background: sw.hex }"
            :title="sw.name"
            @click="selectSkin(sw.idx)"
          ></button>
        </div>
      </div>
    </aside>

    <!-- Main Workspace -->
    <main class="cc-main">
      <header class="cc-topbar">
        <div class="cc-topbar-left">
          <h1>{{ TAB_TITLE_MAP[activeTab] }}</h1>
          <span v-if="readyState" class="cc-topbar-meta">
            CPU {{ readyState.telemetry.cpu_temp_c.toFixed(0) }}°C · GPU {{ readyState.telemetry.gpu_temp_c.toFixed(0) }}°C
          </span>
        </div>
        <div class="cc-topbar-right" v-if="readyState">
          <span v-if="readyState.capabilities.backend_mode === 'mock'" class="badge warn">
            模拟模式
          </span>
          <span class="badge accent">
            {{ readyState.telemetry.fan_cpu_rpm }} / {{ readyState.telemetry.fan_gpu1_rpm }} RPM
          </span>
          <button type="button" class="btn sm" :disabled="refreshing" @click="refreshFull">
            <span v-if="refreshing" class="spinner"></span>
            <span>{{ refreshing ? '同步中' : '刷新' }}</span>
          </button>
        </div>
      </header>

      <section class="cc-content">
        <!-- Connecting State -->
        <div v-if="conn.status === 'connecting'" class="state-card-wrap">
          <div class="state-card">
            <div class="state-card-icon connecting">
              <span class="spinner" style="width: 22px; height: 22px; border-width: 2.5px;"></span>
            </div>
            <div class="state-card-title">正在连接控制中心服务</div>
            <div class="state-card-desc">正在读取本机散热、电源与外设状态，请稍候...</div>
          </div>
        </div>

        <!-- Disconnected Full-Page Retry Card -->
        <div v-else-if="conn.status === 'disconnected'" class="state-card-wrap">
          <div class="state-card">
            <div class="state-card-icon">
              <svg viewBox="0 0 24 24" width="24" height="24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round">
                <circle cx="12" cy="12" r="9" />
                <line x1="12" y1="8" x2="12" y2="12" />
                <line x1="12" y1="16" x2="12.01" y2="16" />
              </svg>
            </div>
            <div class="state-card-title">无法连接到后台控制服务</div>
            <div class="state-card-desc">
              后台守护服务当前未响应，硬件状态读取与设置写入已暂停。确认服务运行后点击下方按钮重新连接。
            </div>
            <button type="button" class="btn primary" :disabled="refreshing" @click="refreshFull">
              <span v-if="refreshing" class="spinner"></span>
              <span>{{ refreshing ? '正在重试...' : '重新连接' }}</span>
            </button>
            <details class="tech-fold" style="width: 100%; text-align: left;">
              <summary>查看连接详情与排查命令</summary>
              <div class="tech-fold-body" style="grid-template-columns: 1fr;">
                <div>错误信息：{{ conn.error }}</div>
                <div>启动服务：<code>sudo systemctl enable --now colorful-ccd</code></div>
                <div>开发模拟：<code>colorful-ccd --mock --session</code></div>
              </div>
            </details>
          </div>
        </div>

        <!-- Active View -->
        <template v-else-if="conn.status === 'ready'">
          <DashboardView
            v-if="activeTab === 'dashboard'"
            :state="conn.state"
            @status="handleStatus"
            @refresh="refreshFull"
            @dirty-change="handleDirtyChange"
          />
          <FanControlView
            v-else-if="activeTab === 'fan'"
            ref="activeViewRef"
            :state="conn.state"
            @status="handleStatus"
            @refresh="refreshFull"
            @dirty-change="handleDirtyChange"
          />
          <KeyboardLedView
            v-else-if="activeTab === 'led'"
            :state="conn.state"
            @status="handleStatus"
            @refresh="refreshFull"
            @dirty-change="handleDirtyChange"
          />
          <BatteryEnergyView
            v-else-if="activeTab === 'battery'"
            :state="conn.state"
            @status="handleStatus"
            @refresh="refreshFull"
            @dirty-change="handleDirtyChange"
          />
          <PerformanceTuningView
            v-else-if="activeTab === 'tuning'"
            ref="activeViewRef"
            :state="conn.state"
            @status="handleStatus"
            @refresh="refreshFull"
            @dirty-change="handleDirtyChange"
          />
          <HotkeysMacroView
            v-else-if="activeTab === 'hotkeys'"
            :state="conn.state"
            @status="handleStatus"
            @refresh="refreshFull"
            @dirty-change="handleDirtyChange"
            @osd="showOsd"
          />
        </template>
      </section>

      <!-- Compact Bottom Status Bar -->
      <footer class="cc-statusbar">
        <div class="status-msg">
          <span class="status-dot" :class="{ warn: statusKind === 'warn', err: statusKind === 'err' }"></span>
          <span>{{ statusText }}</span>
        </div>
        <div class="card-sub">{{ connectionBadgeLabel }}</div>
      </footer>
    </main>

    <!-- Global Top-Right Toast Queue -->
    <StatusToast :items="toasts" @dismiss="dismissToast" />

    <!-- Unsaved Changes Leave Confirmation Dialog -->
    <ConfirmDialog
      :open="pendingTab !== null"
      title="当前页面有未保存的修改"
      message="是否保存当前修改后再切换页面？"
      :alt-text="canSaveCurrentView ? '保存并离开' : undefined"
      :loading="savingBeforeLeave"
      confirm-text="放弃修改"
      cancel-text="留在此页"
      variant="danger"
      @alt="saveAndLeavePage"
      @confirm="confirmLeavePage"
      @cancel="cancelLeavePage"
    />

    <!-- Live OSD Overlay Banner -->
    <div
      v-if="activeOsd && readyState?.fn_osd.osd_enabled !== false"
      class="osd-overlay"
      :class="'pos-' + (readyState?.fn_osd.osd_position || 'bottom_center')"
    >
      <div class="osd-icon-box">FN</div>
      <div>
        <div style="font-weight: 700; font-size: 14px;">{{ activeOsd.title }}</div>
        <div class="card-sub">{{ activeOsd.subtitle }}</div>
      </div>
    </div>
  </div>
</template>
