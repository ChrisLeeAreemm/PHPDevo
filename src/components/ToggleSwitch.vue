<script setup lang="ts">
const props = withDefaults(
  defineProps<{
    checked: boolean;
    disabled?: boolean;
    loading?: boolean;
    title?: string;
  }>(),
  { disabled: false, loading: false, title: '' },
);
const emit = defineEmits<{ (e: 'change', value: boolean): void }>();

function onChange(e: Event) {
  const input = e.target as HTMLInputElement;
  if (props.disabled || props.loading) {
    input.checked = props.checked;
    return;
  }
  emit('change', input.checked);
}
</script>

<template>
  <label
    class="ui-switch"
    :class="{ 'is-disabled': disabled, 'is-loading': loading }"
    :title="title"
  >
    <input
      type="checkbox"
      role="switch"
      :checked="checked"
      :disabled="disabled || loading"
      :aria-checked="checked"
      @change="onChange"
    />
    <span class="ui-switch-track" aria-hidden="true">
      <span class="ui-switch-thumb" />
    </span>
  </label>
</template>
