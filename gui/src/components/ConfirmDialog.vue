<script setup lang="ts">
import { onMounted, onUnmounted } from 'vue';

const props = withDefaults(
  defineProps<{
    open: boolean;
    title: string;
    message: string;
    confirmText?: string;
    cancelText?: string;
    altText?: string;
    loading?: boolean;
    variant?: 'default' | 'danger';
  }>(),
  {
    confirmText: '确认',
    cancelText: '取消',
    altText: undefined,
    loading: false,
    variant: 'default',
  },
);

const emit = defineEmits<{
  (e: 'confirm'): void;
  (e: 'cancel'): void;
  (e: 'alt'): void;
}>();

function handleCancel() {
  if (props.loading) return;
  emit('cancel');
}

function onKeydown(e: KeyboardEvent) {
  if (props.open && !props.loading && e.key === 'Escape') {
    emit('cancel');
  }
}

onMounted(() => window.addEventListener('keydown', onKeydown));
onUnmounted(() => window.removeEventListener('keydown', onKeydown));
</script>

<template>
  <div
    v-if="open"
    class="modal-backdrop"
    role="dialog"
    aria-modal="true"
    :aria-label="title"
    @click.self="handleCancel"
  >
    <div class="modal-dialog">
      <div class="modal-title">{{ title }}</div>
      <div class="modal-body">{{ message }}</div>
      <div class="modal-actions">
        <button type="button" class="btn" :disabled="loading" @click="emit('cancel')">
          {{ cancelText }}
        </button>
        <button
          type="button"
          class="btn"
          :class="variant === 'danger' ? 'danger' : 'primary'"
          :disabled="loading"
          @click="emit('confirm')"
        >
          {{ confirmText }}
        </button>
        <button
          v-if="altText"
          type="button"
          class="btn primary"
          :disabled="loading"
          @click="emit('alt')"
        >
          <span v-if="loading" class="spinner"></span>
          <span>{{ loading ? '保存中...' : altText }}</span>
        </button>
      </div>
    </div>
  </div>
</template>
