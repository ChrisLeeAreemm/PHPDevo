<script setup lang="ts">
import { computed } from 'vue';

const props = defineProps<{ state: string; label?: string }>();

const cls = computed(() => {
  switch (props.state) {
    case 'running':
      return 'badge-green';
    case 'stopped':
      return '';
    case 'exited':
      return 'badge-red';
    case 'starting':
    case 'stopping':
    case 'installed':
      return 'badge-blue';
    case 'not_installed':
    case 'not-installed':
      return '';
    case 'installing':
      return 'badge-amber';
    default:
      return '';
  }
});

const text = computed(() => {
  if (props.label) return props.label;
  switch (props.state) {
    case 'running':
      return '运行中';
    case 'stopped':
      return '已停止';
    case 'exited':
      return '已退出';
    case 'starting':
      return '启动中';
    case 'stopping':
      return '停止中';
    case 'installed':
      return '已安装';
    case 'not_installed':
    case 'not-installed':
      return '未安装';
    case 'installing':
      return '安装中';
    default:
      return props.state;
  }
});
</script>

<template>
  <span class="badge" :class="cls">
    <span v-if="state === 'running'" class="dot" />
    {{ text }}
  </span>
</template>
