<script setup lang="ts">
import { nextTick, onBeforeUnmount, ref, watch } from 'vue';
import { api } from '../api/ipc';
import { errText, formatBytes, type LogFile } from '../types/models';
import Icon from './Icon.vue';
import { confirmAction } from '../utils/confirm';

const props = defineProps<{ file: LogFile | null }>();
const emit = defineEmits<{ (e: 'cleared'): void }>();

const content = ref('');
const loading = ref(false);
const error = ref('');
const autoRefresh = ref(false);
const maxBytes = ref(64 * 1024);
const viewerEl = ref<HTMLElement | null>(null);
let timer: number | null = null;
let stickToBottom = true;

function onScroll() {
  const el = viewerEl.value;
  if (!el) return;
  stickToBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 36;
}

function scrollToBottom() {
  const el = viewerEl.value;
  if (el) el.scrollTop = el.scrollHeight;
}

async function load(silent = false) {
  if (!props.file) {
    content.value = '';
    return;
  }
  if (!silent) loading.value = true;
  error.value = '';
  try {
    const next = await api.logTail(props.file.path, maxBytes.value);
    const changed = next !== content.value;
    content.value = next;
    // 实时刷新且用户位于底部时跟随最新内容；用户向上滚动查看历史时不打断
    if (changed && autoRefresh.value && stickToBottom) {
      await nextTick();
      scrollToBottom();
    }
  } catch (e) {
    error.value = errText(e);
    if (!silent) content.value = '';
  } finally {
    if (!silent) loading.value = false;
  }
}

async function clear() {
  if (!props.file) return;
  if (!(await confirmAction(`确认清空日志 ${props.file.id}？`, { title: '清空日志', okLabel: '清空', cancelLabel: '取消' }))) return;
  try {
    await api.logClear(props.file.path);
    emit('cleared');
    await load();
  } catch (e) {
    error.value = errText(e);
  }
}

function setAuto(v: boolean) {
  autoRefresh.value = v;
  if (timer) {
    window.clearInterval(timer);
    timer = null;
  }
  if (v) {
    stickToBottom = true;
    timer = window.setInterval(() => {
      void load(true);
    }, 2000);
    void load(true).then(async () => {
      await nextTick();
      scrollToBottom();
    });
  }
}

watch(
  () => props.file?.path,
  () => {
    stickToBottom = true;
    load();
  },
  { immediate: true },
);

watch(maxBytes, () => load());

onBeforeUnmount(() => {
  if (timer) window.clearInterval(timer);
});

defineExpose({ reload: load });
</script>

<template>
  <div class="card" style="display: flex; flex-direction: column; gap: 10px; min-width: 0">
    <template v-if="file">
      <div class="row-wrap">
        <div style="min-width: 0">
          <div class="card-title" style="margin-bottom: 2px">
            <Icon name="logs" /> {{ file.id }}
          </div>
          <div class="tiny muted break">{{ file.path }}</div>
        </div>
        <span class="spacer" />
        <select v-model.number="maxBytes" class="input-sm" style="width: auto">
          <option :value="16 * 1024">末尾 16 KB</option>
          <option :value="64 * 1024">末尾 64 KB</option>
          <option :value="256 * 1024">末尾 256 KB</option>
          <option :value="1024 * 1024">末尾 1 MB</option>
        </select>
        <label class="checkbox small" title="每 2 秒自动刷新，并跟随最新内容滚动到底部">
          <input type="checkbox" :checked="autoRefresh" @change="setAuto(($event.target as HTMLInputElement).checked)" /> 实时刷新
        </label>
        <button class="btn btn-sm" :disabled="loading" @click="load()"><Icon name="refresh" :size="12" /> 刷新</button>
        <button class="btn btn-sm btn-danger" @click="clear"><Icon name="trash" :size="12" /> 清空</button>
      </div>
      <div v-if="error" class="alert alert-error">{{ error }}</div>
      <pre ref="viewerEl" class="log-viewer" @scroll="onScroll">{{ content || '（日志为空）' }}</pre>
      <div class="tiny muted">
        文件大小 {{ formatBytes(file.size) }}<span v-if="file.modified_at"> · 修改于 {{ file.modified_at }}</span>
        <span v-if="loading"> · <span class="spin" /> 读取中</span>
        <span v-if="autoRefresh"> · 实时刷新中，向上滚动可查看历史内容</span>
      </div>
    </template>
    <div v-else class="empty">从左侧选择一个日志文件查看末尾内容</div>
  </div>
</template>
