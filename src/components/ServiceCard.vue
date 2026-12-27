<script setup lang="ts">
import { computed } from 'vue';
import StatusBadge from './StatusBadge.vue';
import Icon from './Icon.vue';
import type { ServiceStatus } from '../types/models';

const props = defineProps<{
  status: ServiceStatus;
  busy?: boolean;
  installed?: boolean;
  installHint?: string;
  showRestart?: boolean;
}>();
const emit = defineEmits<{ (e: 'start'): void; (e: 'stop'): void; (e: 'restart'): void }>();

const running = computed(() => props.status.state === 'running');
const stateForBadge = computed(() => (props.installed === false ? 'not_installed' : props.status.state));
</script>

<template>
  <div class="service-card">
    <div class="sc-head">
      <span class="sc-name">{{ status.label }}</span>
      <StatusBadge :state="stateForBadge" />
      <span class="spacer" />
      <span v-if="status.pid" class="tiny muted mono">PID {{ status.pid }}</span>
    </div>
    <div class="sc-meta">
      <span v-if="installed === false" class="muted">{{ installHint || '运行时未安装' }}</span>
      <span v-else-if="status.started_at">启动于 {{ status.started_at }}</span>
      <span v-else class="muted">未运行</span>
      <span v-if="status.log_id" class="tiny muted mono">{{ status.log_id }}</span>
    </div>
    <div class="sc-actions">
      <button
        v-if="!running"
        class="btn btn-sm btn-primary"
        :disabled="busy || installed === false"
        @click="emit('start')"
      >
        <Icon name="play" :size="12" /> 启动
      </button>
      <button v-else class="btn btn-sm" :disabled="busy" @click="emit('stop')">
        <Icon name="stop" :size="12" /> 停止
      </button>
      <button
        v-if="showRestart !== false"
        class="btn btn-sm"
        :disabled="busy || !running"
        @click="emit('restart')"
      >
        <Icon name="refresh" :size="12" /> 重启
      </button>
      <slot />
    </div>
  </div>
</template>
