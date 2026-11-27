<script lang="ts">
export interface DarkSelectOption<T extends string | number = string | number> {
  value: T;
  label: string;
}

export interface DarkSelectGroup<T extends string | number = string | number> {
  group: string;
  options: readonly DarkSelectOption<T>[];
}
</script>

<script setup lang="ts" generic="T extends string | number">
import { computed, nextTick, onBeforeUnmount, onMounted, ref } from 'vue';

const props = defineProps<{
  modelValue: T;
  options?: readonly DarkSelectOption<T>[];
  groups?: readonly DarkSelectGroup<T>[];
  disabled?: boolean;
  placeholder?: string;
}>();

const emit = defineEmits<{
  (e: 'update:modelValue', value: T): void;
  (e: 'change', value: T): void;
}>();

const root = ref<HTMLElement | null>(null);
const triggerEl = ref<HTMLButtonElement | null>(null);
const open = ref(false);
const openUp = ref(false);
const alignRight = ref(false);
const highlighted = ref(-1);

const flat = computed<readonly DarkSelectOption<T>[]>(() => {
  if (props.groups && props.groups.length > 0) {
    return props.groups.flatMap((g) => g.options);
  }
  return props.options ?? [];
});

const currentLabel = computed(() => {
  const hit = flat.value.find((o) => o.value === props.modelValue);
  return hit ? hit.label : (props.placeholder ?? '请选择');
});

function closeMenu() {
  open.value = false;
  highlighted.value = -1;
}

function openMenu() {
  if (props.disabled) return;
  const el = root.value;
  if (el) {
    const rect = el.getBoundingClientRect();
    const spaceBelow = window.innerHeight - rect.bottom;
    openUp.value = spaceBelow < 260 && rect.top > spaceBelow;
    alignRight.value = rect.left + 300 > window.innerWidth;
  }
  highlighted.value = flat.value.findIndex((o) => o.value === props.modelValue);
  open.value = true;
}

function toggle() {
  if (open.value) closeMenu();
  else openMenu();
}

function choose(value: T) {
  emit('update:modelValue', value);
  emit('change', value);
  closeMenu();
}

function scrollHighlightedIntoView() {
  void nextTick(() => {
    const el = root.value?.querySelector('.dark-select-option.highlighted');
    if (el instanceof HTMLElement) el.scrollIntoView({ block: 'nearest' });
  });
}

function onKeydown(ev: KeyboardEvent) {
  if (props.disabled) return;
  const count = flat.value.length;
  if (ev.key === 'Tab') {
    // Never leave a floating menu behind when focus moves on.
    if (open.value) closeMenu();
    return;
  }
  if (ev.key === 'Escape') {
    if (open.value) {
      ev.preventDefault();
      closeMenu();
      triggerEl.value?.focus();
    }
    return;
  }
  if (ev.key === 'ArrowDown' || ev.key === 'ArrowUp') {
    ev.preventDefault();
    if (!open.value) {
      openMenu();
      scrollHighlightedIntoView();
      return;
    }
    if (count === 0) return;
    if (ev.key === 'ArrowDown') highlighted.value = highlighted.value < 0 ? 0 : (highlighted.value + 1) % count;
    else highlighted.value = highlighted.value <= 0 ? count - 1 : highlighted.value - 1;
    scrollHighlightedIntoView();
    return;
  }
  if ((ev.key === 'Home' || ev.key === 'End') && open.value && count > 0) {
    ev.preventDefault();
    highlighted.value = ev.key === 'Home' ? 0 : count - 1;
    scrollHighlightedIntoView();
    return;
  }
  if (ev.key === 'Enter' || ev.key === ' ') {
    ev.preventDefault();
    if (!open.value) {
      openMenu();
      scrollHighlightedIntoView();
      return;
    }
    const item = flat.value[highlighted.value];
    if (item) choose(item.value);
    else closeMenu();
  }
}

function onFocusOut(ev: FocusEvent) {
  const next = ev.relatedTarget;
  if (!open.value) return;
  if (next instanceof Node && root.value?.contains(next)) return;
  // relatedTarget is null when clicking a non-focusable area: the document mousedown handler covers it.
  if (next instanceof Node) closeMenu();
}

function onDocMouseDown(ev: MouseEvent) {
  if (!open.value) return;
  const target = ev.target;
  if (root.value && target instanceof Node && !root.value.contains(target)) {
    closeMenu();
  }
}

function indexOfOption(value: T): number {
  return flat.value.findIndex((o) => o.value === value);
}

onMounted(() => document.addEventListener('mousedown', onDocMouseDown));
onBeforeUnmount(() => document.removeEventListener('mousedown', onDocMouseDown));
</script>

<template>
  <div ref="root" class="dark-select" :class="{ open, disabled }" @keydown="onKeydown" @focusout="onFocusOut">
    <button
      ref="triggerEl"
      type="button"
      class="dark-select-trigger"
      :disabled="disabled"
      aria-haspopup="listbox"
      :aria-expanded="open"
      @click="toggle"
    >
      <span class="dark-select-label">{{ currentLabel }}</span>
      <svg class="dark-select-caret" viewBox="0 0 12 12" width="12" height="12" aria-hidden="true">
        <path d="M2.5 4.5 6 8l3.5-3.5" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" />
      </svg>
    </button>

    <div
      v-if="open"
      class="dark-select-menu"
      :class="{ up: openUp, right: alignRight }"
      role="listbox"
    >
      <template v-if="groups && groups.length > 0">
        <template v-for="grp in groups" :key="grp.group">
          <div class="dark-select-group">{{ grp.group }}</div>
          <button
            v-for="opt in grp.options"
            :key="String(opt.value)"
            type="button"
            tabindex="-1"
            class="dark-select-option"
            :class="{ selected: opt.value === modelValue, highlighted: indexOfOption(opt.value) === highlighted }"
            role="option"
            :aria-selected="opt.value === modelValue"
            @click="choose(opt.value)"
          >
            {{ opt.label }}
          </button>
        </template>
      </template>
      <template v-else>
        <button
          v-for="opt in options ?? []"
          :key="String(opt.value)"
          type="button"
          tabindex="-1"
          class="dark-select-option"
          :class="{ selected: opt.value === modelValue, highlighted: indexOfOption(opt.value) === highlighted }"
          role="option"
          :aria-selected="opt.value === modelValue"
          @click="choose(opt.value)"
        >
          {{ opt.label }}
        </button>
      </template>
    </div>
  </div>
</template>
