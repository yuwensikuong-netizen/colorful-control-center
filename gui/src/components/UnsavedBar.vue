<script setup lang="ts">
withDefaults(
  defineProps<{
    visible: boolean;
    loading?: boolean;
    message?: string;
    applyDisabled?: boolean;
    applyLabel?: string;
    revertLabel?: string;
  }>(),
  {
    loading: false,
    message: '有未保存修改',
    applyDisabled: false,
    applyLabel: '立即应用',
    revertLabel: '还原',
  },
);

const emit = defineEmits<{
  (e: 'apply'): void;
  (e: 'revert'): void;
}>();
</script>

<template>
  <Transition name="unsaved-bar">
    <div v-if="visible" class="unsaved-bar" role="region" aria-label="未保存修改操作栏">
      <div class="unsaved-bar-info">
        <span class="unsaved-bar-dot"></span>
        <span>{{ message }}</span>
      </div>
      <div class="unsaved-bar-actions">
        <button
          type="button"
          class="btn sm"
          :disabled="loading"
          @click="emit('revert')"
        >
          {{ revertLabel }}
        </button>
        <button
          type="button"
          class="btn sm primary"
          :disabled="loading || applyDisabled"
          @click="emit('apply')"
        >
          <span v-if="loading" class="spinner"></span>
          <span>{{ loading ? '应用中...' : applyLabel }}</span>
        </button>
      </div>
    </div>
  </Transition>
</template>
