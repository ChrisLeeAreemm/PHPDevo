<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import Icon from './Icon.vue';
import { useSitesStore } from '../stores/sites';
import { SITE_KIND_LABELS, type Site, type SiteDeleteReport } from '../types/models';

const props = defineProps<{ visible: boolean; site: Site | null }>();
const emit = defineEmits<{
  (e: 'close'): void;
  (e: 'deleted', report: SiteDeleteReport): void;
}>();

const sites = useSitesStore();

const deleteConfig = ref(true);
const deleteDir = ref(false);
const submitting = ref(false);
const errorMsg = ref('');

const isCli = computed(() => props.site?.kind === 'webman');
const title = computed(() => (isCli.value ? '删除 CLI 项目' : '删除站点'));
const configLabel = computed(() => (isCli.value ? '删除项目配置' : '删除站点配置'));
const configDesc = computed(() =>
  isCli.value
    ? '停止项目进程并移除项目记录与启动配置'
    : '停止关联的 CLI 项目并移除站点配置、hosts 记录与 HTTPS 证书',
);
const kindLabel = computed(() => (props.site ? SITE_KIND_LABELS[props.site.kind] : ''));
const noneSelected = computed(() => !deleteConfig.value && !deleteDir.value);
const summary = computed(() => {
  const parts: string[] = [];
  if (deleteConfig.value) parts.push(isCli.value ? '项目配置' : '站点配置');
  if (deleteDir.value) parts.push('代码目录（永久删除）');
  return parts.length ? parts.join('、') : '未选择任何内容';
});
const canSubmit = computed(() => !submitting.value && !!props.site && !noneSelected.value);

function reset() {
  deleteConfig.value = true;
  deleteDir.value = false;
  submitting.value = false;
  errorMsg.value = '';
}

watch(
  () => [props.visible, props.site?.id] as const,
  ([visible]) => {
    if (visible) reset();
  },
);

function close() {
  if (submitting.value) return;
  emit('close');
}

function onKeydown(e: KeyboardEvent) {
  if (e.key === 'Escape' && props.visible) {
    e.preventDefault();
    close();
  }
}

onMounted(() => window.addEventListener('keydown', onKeydown));
onBeforeUnmount(() => window.removeEventListener('keydown', onKeydown));

async function submit() {
  if (!props.site || submitting.value || !canSubmit.value) return;
  submitting.value = true;
  errorMsg.value = '';
  try {
    const res = await sites.remove(props.site.id, {
      delete_config: deleteConfig.value,
      delete_dir: deleteDir.value,
    });
    if (!res.ok) {
      errorMsg.value = res.error || '删除失败，请稍后重试';
      return;
    }
    if (res.report) emit('deleted', res.report);
    emit('close');
  } finally {
    submitting.value = false;
  }
}
</script>

<template>
  <div v-if="visible && site" class="modal-mask" @click.self="close">
    <div class="modal delete-modal" role="dialog" aria-modal="true" :aria-label="title">
      <div class="modal-head delete-head">
        <span class="delete-title-icon"><Icon name="trash" :size="15" /></span>
        <span>{{ title }}</span>
        <span class="spacer" />
        <button
          type="button"
          class="btn btn-ghost btn-icon"
          :disabled="submitting"
          aria-label="关闭"
          title="关闭（Esc）"
          @click="close"
        >
          <Icon name="close" :size="14" />
        </button>
      </div>

      <div class="modal-body delete-body">
        <div class="delete-target">
          <div class="delete-target-head">
            <strong>{{ site.name }}</strong>
            <span class="badge" :class="isCli ? 'badge-violet' : site.kind === 'php' ? 'badge-blue' : ''">{{ kindLabel }}</span>
            <span class="tiny muted mono">{{ site.id }}</span>
          </div>
          <div class="delete-target-path mono break">{{ site.root }}</div>
          <div v-if="!isCli && site.hosts.length" class="tiny muted break">域名：{{ site.hosts.join(', ') }}</div>
          <div v-else-if="!isCli" class="tiny muted">端口：{{ site.listen_port }}</div>
        </div>

        <div class="delete-tip">删除操作不可撤销，请选择要同时清理的内容：</div>

        <div class="del-options">
          <div class="del-option" :class="{ on: deleteConfig }">
            <label class="del-head">
              <input v-model="deleteConfig" type="checkbox" :disabled="submitting" />
              <div class="del-main">
                <div class="del-name">{{ configLabel }}</div>
                <div class="del-desc">{{ configDesc }}</div>
              </div>
            </label>
          </div>

          <div class="del-option danger" :class="{ on: deleteDir }">
            <label class="del-head">
              <input v-model="deleteDir" type="checkbox" :disabled="submitting" />
              <div class="del-main">
                <div class="del-name">删除代码目录</div>
                <div class="del-desc">
                  永久删除站点根目录及其中所有文件（不可恢复）：
                  <div class="del-path mono break">{{ site.root }}</div>
                </div>
              </div>
            </label>
          </div>
        </div>

        <div class="delete-summary" :class="{ none: noneSelected }">
          <span class="delete-summary-label">将删除</span>
          <span class="break">{{ summary }}</span>
        </div>

        <div v-if="errorMsg" class="alert alert-error delete-error">{{ errorMsg }}</div>
      </div>

      <div class="modal-foot">
        <button type="button" class="btn" :disabled="submitting" @click="close">取消</button>
        <button type="button" class="btn btn-danger-solid" :disabled="!canSubmit" @click="submit">
          <span v-if="submitting" class="spin" /><Icon v-else name="trash" :size="13" />
          {{ submitting ? '正在删除…' : '确认删除' }}
        </button>
      </div>
    </div>
  </div>
</template>

<style scoped>
.delete-modal {
  width: min(560px, 94vw);
  max-height: 90vh;
}
.delete-head {
  gap: 10px;
}
.delete-title-icon {
  width: 28px;
  height: 28px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  border-radius: 9px;
  background: var(--danger-soft);
  color: var(--danger);
  border: 1px solid color-mix(in srgb, var(--danger) 22%, transparent);
}
.delete-body {
  gap: 12px;
}
.delete-target {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 12px 14px;
  border-radius: 12px;
  border: 1px solid var(--border);
  background: var(--panel-2);
}
.delete-target-head {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}
.delete-target-path {
  font-size: 12px;
  color: var(--text-2);
  line-height: 1.5;
}
.delete-tip {
  font-size: 12.5px;
  color: var(--text-2);
  line-height: 1.6;
}
.del-options {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.del-option {
  padding: 11px 13px;
  border-radius: 12px;
  border: 1px solid var(--border);
  background: var(--panel-2);
  transition: border-color 0.15s, background 0.15s, box-shadow 0.15s;
}
.del-option.on {
  border-color: color-mix(in srgb, var(--primary) 36%, var(--border));
  background: color-mix(in srgb, var(--primary-soft) 55%, var(--panel-2));
  box-shadow: 0 1px 2px rgba(15, 23, 42, 0.04);
}
.del-option.danger.on {
  border-color: color-mix(in srgb, var(--danger) 34%, var(--border));
  background: color-mix(in srgb, var(--danger-soft) 60%, var(--panel-2));
}
.del-head {
  display: flex;
  align-items: flex-start;
  gap: 10px;
  cursor: pointer;
  user-select: none;
}
.del-head input[type='checkbox'] {
  appearance: none;
  -webkit-appearance: none;
  flex: none;
  position: relative;
  width: 18px;
  height: 18px;
  margin: 1px 0 0;
  border-radius: 6px;
  border: 1.5px solid var(--border-strong);
  background: var(--input-bg);
  cursor: pointer;
  transition: background 0.15s, border-color 0.15s, box-shadow 0.15s;
}
.del-head input[type='checkbox']:hover:not(:disabled) {
  border-color: var(--primary);
}
.del-option.danger .del-head input[type='checkbox']:hover:not(:disabled) {
  border-color: var(--danger);
}
.del-head input[type='checkbox']:focus-visible {
  outline: none;
  box-shadow: 0 0 0 3px color-mix(in srgb, var(--primary) 22%, transparent);
}
.del-option.danger .del-head input[type='checkbox']:focus-visible {
  box-shadow: 0 0 0 3px color-mix(in srgb, var(--danger) 22%, transparent);
}
.del-head input[type='checkbox']:checked {
  background: var(--primary);
  border-color: var(--primary);
}
.del-option.danger .del-head input[type='checkbox']:checked {
  background: var(--danger);
  border-color: var(--danger);
}
.del-head input[type='checkbox']:checked::after {
  content: '';
  position: absolute;
  left: 5px;
  top: 1.5px;
  width: 5px;
  height: 9px;
  border: solid #fff;
  border-width: 0 2px 2px 0;
  transform: rotate(45deg);
}
.del-head input[type='checkbox']:disabled {
  opacity: 0.6;
  cursor: not-allowed;
}
.del-main {
  flex: 1;
  min-width: 0;
}
.del-name {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
  font-size: 13.5px;
  font-weight: 600;
  color: var(--text);
  line-height: 1.45;
}
.del-desc {
  margin-top: 2px;
  font-size: 12px;
  line-height: 1.55;
  color: var(--text-2);
}
.del-path {
  margin-top: 5px;
  padding: 5px 8px;
  border-radius: 7px;
  border: 1px solid var(--border);
  background: var(--panel);
  color: var(--text-2);
  font-size: 11.5px;
}
.delete-summary {
  display: flex;
  align-items: baseline;
  gap: 8px;
  padding: 9px 12px;
  border-radius: 10px;
  border: 1px solid var(--border);
  background: var(--panel-2);
  font-size: 12.5px;
  line-height: 1.5;
  color: var(--text-2);
}
.delete-summary.none {
  border-color: color-mix(in srgb, var(--danger) 25%, var(--border));
  color: var(--danger);
}
.delete-summary-label {
  flex: none;
  font-size: 12px;
  font-weight: 600;
  color: var(--text);
}
.delete-summary.none .delete-summary-label {
  color: var(--danger);
}
.delete-error {
  margin: 0;
  font-size: 12.5px;
}
</style>
