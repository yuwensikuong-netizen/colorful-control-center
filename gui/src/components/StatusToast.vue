<script setup lang="ts">
import type { ToastItem } from '../api/ipc';

defineProps<{
  items: readonly ToastItem[];
}>();

const emit = defineEmits<{
  (e: 'dismiss', id: number): void;
}>();
</script>

<template>
  <TransitionGroup name="toast" tag="div" class="toast-stack" aria-live="polite">
    <div
      v-for="item in items"
      :key="item.id"
      class="toast-item"
      :class="'toast-' + item.kind"
      :role="item.kind === 'err' ? 'alert' : 'status'"
    >
      <span class="toast-indicator"></span>
      <div class="toast-body">
        <div class="toast-msg">{{ item.message }}</div>
        <div v-if="item.detail" class="toast-detail">{{ item.detail }}</div>
      </div>
      <button
        type="button"
        class="toast-close"
        aria-label="关闭通知"
        @click="emit('dismiss', item.id)"
      >
        ×
      </button>
    </div>
  </TransitionGroup>
</template>
