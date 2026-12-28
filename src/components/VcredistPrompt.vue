<script setup lang="ts">
import { computed } from 'vue';
import Icon from './Icon.vue';
import { useAppStore } from '../stores/app';
import { useRuntimesStore } from '../stores/runtimes';
import { vcredistStage } from '../utils/vcredist';

const app = useAppStore();
const runtimes = useRuntimesStore();

const setup = computed(() => runtimes.vcredistSetup);
const active = computed(() => !!runtimes.vcredistSetup);
const stage = computed(() => vcredistStage(runtimes.progress['vcredist'] ?? null));
const downloaded = computed(() => runtimes.list.some((r) => r.id === 'vcredist' && r.installed));
const busyText = computed(() => {
  const phase = runtimes.progress['vcredist']?.phase;
  if (phase === 'install') return '正在安装…';
  if (phase === 'download' || phase === 'verify' || phase === 'extract') return '下载中…';
  return '准备中…';
});
</script>

<template>
  <div v-if="app.prereq && !app.prereq.vcredist_ok" class="alert alert-warn vc-prompt">
    <Icon name="warning" :size="16" />
    <div class="vc-main">
      <div>
        <strong>未检测到 Visual C++ 2015-2022 x64 运行库</strong>：缺少它时 php-cgi / mysqld 等会启动即退出。
        <template v-if="!active">点击右侧按钮将自动下载并静默安装，无需手动操作。</template>
      </div>
      <div v-if="active && setup" class="vc-progress" role="status" aria-live="polite">
        <div class="vc-progress-head">
          <span class="spin vc-spinner" aria-hidden="true" />
          <span class="vc-progress-title">{{ stage.label }}</span>
          <span v-if="stage.percent != null" class="vc-progress-pct">{{ stage.percent }}%</span>
          <span class="vc-progress-time">已用时 {{ setup.elapsed }}s</span>
        </div>
        <div class="vc-bar" :class="{ indeterminate: stage.percent == null }">
          <div
            v-if="stage.percent != null"
            class="vc-bar-fill"
            :style="{ width: stage.percent + '%' }"
          />
        </div>
        <div class="vc-progress-detail">{{ stage.detail }}</div>
      </div>
    </div>
    <button v-if="!active" class="btn btn-sm btn-primary vc-btn" @click="runtimes.setupVcredist()">
      <Icon name="download" :size="13" /> {{ downloaded ? '安装 VC++ 运行库' : '下载并安装' }}
    </button>
    <button v-else class="btn btn-sm vc-btn" disabled>
      <span class="spin" aria-hidden="true" /> {{ busyText }}
    </button>
  </div>
</template>

<style scoped>
.vc-prompt {
  align-items: flex-start;
}
.vc-main {
  flex: 1;
  min-width: 0;
}
.vc-btn {
  flex-shrink: 0;
  white-space: nowrap;
}
.vc-progress {
  margin-top: 10px;
}
.vc-progress-head {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 13px;
}
.vc-spinner {
  flex-shrink: 0;
}
.vc-progress-title {
  font-weight: 600;
  color: var(--text, #0f172a);
}
.vc-progress-pct {
  font-size: 12px;
  font-weight: 600;
  color: var(--primary, #2563eb);
  font-variant-numeric: tabular-nums;
}
.vc-progress-time {
  margin-left: auto;
  font-size: 11.5px;
  color: var(--text-3, #64748b);
  font-variant-numeric: tabular-nums;
  flex-shrink: 0;
}
.vc-bar {
  position: relative;
  height: 7px;
  border-radius: 999px;
  background: rgba(100, 116, 139, 0.16);
  overflow: hidden;
  margin: 8px 0 6px;
}
.vc-bar-fill {
  position: relative;
  height: 100%;
  border-radius: 999px;
  background: linear-gradient(90deg, #3b82f6, #22c1c3);
  transition: width 0.35s cubic-bezier(0.4, 0, 0.2, 1);
  overflow: hidden;
}
.vc-bar-fill::after {
  content: '';
  position: absolute;
  inset: 0;
  background: linear-gradient(100deg, transparent 20%, rgba(255, 255, 255, 0.6) 50%, transparent 80%);
  transform: translateX(-100%);
  animation: vc-shine 1.3s ease-in-out infinite;
}
@keyframes vc-shine {
  to {
    transform: translateX(100%);
  }
}
.vc-bar.indeterminate::before {
  content: '';
  position: absolute;
  top: 0;
  bottom: 0;
  width: 35%;
  border-radius: 999px;
  background: linear-gradient(90deg, #3b82f6, #22c1c3);
  animation: vc-slide 1.1s cubic-bezier(0.4, 0, 0.2, 1) infinite;
}
@keyframes vc-slide {
  0% {
    left: -35%;
  }
  100% {
    left: 100%;
  }
}
.vc-progress-detail {
  font-size: 12px;
  color: var(--text-2, #475569);
  font-variant-numeric: tabular-nums;
}
</style>
