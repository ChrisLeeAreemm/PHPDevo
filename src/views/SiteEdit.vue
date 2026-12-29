<script setup lang="ts">
import { computed, onMounted, reactive, ref, watch } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import SiteForm from '../components/SiteForm.vue';
import LogViewer from '../components/LogViewer.vue';
import Icon from '../components/Icon.vue';
import { api } from '../api/ipc';
import { useSitesStore } from '../stores/sites';
import { useAppStore } from '../stores/app';
import { REWRITE_PRESETS } from '../rewritePresets';
import {
  errText,
  formatBytes,
  type LogFile,
  type Site,
  type SiteConfigView,
  type SiteInput,
  type SitePatch,
} from '../types/models';

type TabId = 'base' | 'rewrite' | 'advanced' | 'config' | 'logs';

const tabs: { id: TabId; label: string }[] = [
  { id: 'base', label: '基础设置' },
  { id: 'rewrite', label: '伪静态' },
  { id: 'advanced', label: '高级配置' },
  { id: 'config', label: '配置文件' },
  { id: 'logs', label: '日志列表' },
];

const route = useRoute();
const router = useRouter();
const sites = useSitesStore();
const app = useAppStore();

const mode = computed<'create' | 'edit'>(() => (route.name === 'site-new' ? 'create' : 'edit'));
const siteId = computed(() => (route.params.id as string) || '');
const site = ref<Site | null>(null);
const installedPhp = ref<string[]>([]);
const loading = ref(true);
const busy = ref(false);
const activeTab = ref<TabId>('base');

const engineLabel = computed(() => (app.settings?.engine === 'apache' ? 'Apache' : 'Nginx'));
const isWeb = computed(() => site.value?.kind === 'php' || site.value?.kind === 'static');
const groupChoices = computed(() => {
  const set = new Set<string>();
  for (const s of sites.list) {
    const g = (s.group ?? '').trim();
    if (g) set.add(g);
  }
  return Array.from(set).sort((a, b) => a.localeCompare(b, 'zh-CN'));
});

// ---- 伪静态 ----
const rewriteForm = reactive({ preset: 'none', custom: '' });
const rewriteSaving = ref(false);
const rewriteLoading = ref(false);
const currentPreset = computed(
  () => REWRITE_PRESETS.find((p) => p.id === rewriteForm.preset) ?? REWRITE_PRESETS[0],
);

async function fetchRewriteTemplate(preset: string): Promise<string> {
  if (preset === 'none') return '';
  try {
    return await api.rewriteTemplate(preset, app.settings?.engine ?? null);
  } catch (e) {
    app.toast('error', '读取伪静态模板失败', errText(e));
    return '';
  }
}

/// 切换模板：把模板的默认规则填入可编辑文本框（用户可继续在此基础上修改）。
async function onRewritePresetChange(e: Event) {
  const preset = (e.target as HTMLSelectElement).value;
  rewriteForm.preset = preset;
  if (preset === 'none') {
    rewriteForm.custom = '';
    return;
  }
  rewriteLoading.value = true;
  try {
    rewriteForm.custom = await fetchRewriteTemplate(preset);
  } finally {
    rewriteLoading.value = false;
  }
}

// ---- 高级配置 ----
const advForm = reactive({
  error_log: true,
  access_log: true,
  log_daily: false,
  page_cache: false,
  gzip: true,
  autoindex: false,
});
const advSaving = ref(false);

// ---- 配置文件 ----
const config = ref<SiteConfigView | null>(null);
const configLoading = ref(false);

// ---- 日志列表 ----
const siteLogs = ref<LogFile[]>([]);
const logsLoading = ref(false);
const selectedLog = ref<LogFile | null>(null);
const logViewer = ref<InstanceType<typeof LogViewer> | null>(null);

async function syncRewriteFromSite() {
  const s = site.value;
  rewriteForm.preset = s?.rewrite_preset || 'none';
  rewriteForm.custom = s?.rewrite_custom || '';
  // 历史站点只有预设、没有保存规则内容时，读取模板填入可编辑文本框
  if (rewriteForm.preset !== 'none' && !rewriteForm.custom.trim()) {
    rewriteLoading.value = true;
    try {
      rewriteForm.custom = await fetchRewriteTemplate(rewriteForm.preset);
    } finally {
      rewriteLoading.value = false;
    }
  }
}

function syncAdvFromSite() {
  const s = site.value;
  advForm.error_log = s?.error_log ?? true;
  advForm.access_log = s?.access_log ?? true;
  advForm.log_daily = s?.log_daily ?? false;
  advForm.page_cache = s?.page_cache ?? false;
  advForm.gzip = s?.gzip ?? true;
  advForm.autoindex = s?.autoindex ?? false;
}

async function syncFromSite() {
  await syncRewriteFromSite();
  syncAdvFromSite();
}

async function loadConfig() {
  if (!siteId.value) return;
  configLoading.value = true;
  try {
    config.value = await api.siteGetConfig(siteId.value);
  } catch (e) {
    app.toast('error', '读取站点配置失败', errText(e));
    config.value = null;
  } finally {
    configLoading.value = false;
  }
}

async function loadLogs() {
  if (!siteId.value) return;
  logsLoading.value = true;
  try {
    siteLogs.value = await api.siteLogs(siteId.value);
    if (!selectedLog.value || !siteLogs.value.some((f) => f.path === selectedLog.value?.path)) {
      selectedLog.value = siteLogs.value[0] ?? null;
    }
  } catch (e) {
    app.toast('error', '读取站点日志失败', errText(e));
    siteLogs.value = [];
  } finally {
    logsLoading.value = false;
  }
}

async function loadSite() {
  if (mode.value !== 'edit' || !siteId.value) return;
  try {
    site.value = await api.siteGet(siteId.value);
    await syncFromSite();
  } catch (e) {
    app.toast('error', '读取站点失败', errText(e));
    router.replace('/sites');
  }
}

async function refreshAfterSave() {
  await sites.refresh();
  await loadSite();
  if (activeTab.value === 'config') await loadConfig();
  if (activeTab.value === 'logs') await loadLogs();
}

onMounted(async () => {
  void sites.refresh();
  try {
    const versions = await api.phpListVersions();
    installedPhp.value = versions.filter((v) => v.installed).map((v) => v.version);
  } catch {
    /* ignore */
  }
  await loadSite();
  loading.value = false;
});

watch(activeTab, async (t) => {
  if (t === 'rewrite') await syncRewriteFromSite();
  else if (t === 'advanced') syncAdvFromSite();
  else if (t === 'config') await loadConfig();
  else if (t === 'logs') await loadLogs();
});

async function onSubmit(payload: SiteInput | SitePatch) {
  busy.value = true;
  try {
    if (mode.value === 'create') {
      const created = await sites.create(payload as SiteInput);
      if (created) router.push('/sites');
    } else {
      const updated = await sites.update(siteId.value, payload as SitePatch);
      if (updated) {
        site.value = updated;
        await syncFromSite();
        if (activeTab.value === 'config') await loadConfig();
        if (activeTab.value === 'logs') await loadLogs();
      }
    }
  } finally {
    busy.value = false;
  }
}

async function saveRewrite() {
  rewriteSaving.value = true;
  try {
    const updated = await sites.update(siteId.value, {
      rewrite_preset: rewriteForm.preset,
      rewrite_custom: rewriteForm.preset === 'none' ? '' : rewriteForm.custom,
    });
    if (updated) await refreshAfterSave();
  } finally {
    rewriteSaving.value = false;
  }
}

async function saveAdvanced() {
  advSaving.value = true;
  try {
    const updated = await sites.update(siteId.value, { ...advForm });
    if (updated) await refreshAfterSave();
  } finally {
    advSaving.value = false;
  }
}

async function revealPath(path: string) {
  if (!path) return;
  try {
    await api.appRevealPath(path);
  } catch (e) {
    app.toast('error', '无法在资源管理器中显示', errText(e));
  }
}

async function copyConfig() {
  try {
    await navigator.clipboard.writeText(config.value?.content ?? '');
    app.toast('success', '已复制配置内容');
  } catch {
    app.toast('warn', '复制失败', '请手动选中文本复制');
  }
}

async function afterLogClear() {
  await loadLogs();
  logViewer.value?.reload();
}
</script>

<template>
  <div class="page">
    <div class="page-head">
      <div v-if="mode !== 'create'">
        <p>站点：{{ site?.name ?? siteId }}</p>
      </div>
      <span class="spacer" />
      <button
        type="button"
        class="btn btn-icon site-back-btn"
        title="返回列表"
        aria-label="返回列表"
        @click="router.push('/sites')"
      >
        <Icon name="chevron-left" :size="16" />
      </button>
    </div>

    <div v-if="loading" class="empty"><span class="spin" /> 正在加载…</div>

    <template v-else-if="mode === 'create'">
      <SiteForm
        mode="create"
        :initial="null"
        :php-versions="installedPhp"
        :group-options="groupChoices"
        :busy="busy"
        @submit="onSubmit"
        @cancel="router.push('/sites')"
        @reveal="revealPath"
      />
    </template>

    <template v-else>
      <div class="tabs" role="tablist">
        <button
          v-for="t in tabs"
          :key="t.id"
          type="button"
          role="tab"
          class="tab"
          :class="{ active: activeTab === t.id }"
          :aria-selected="activeTab === t.id"
          @click="activeTab = t.id"
        >
          {{ t.label }}
        </button>
      </div>

      <!-- 基础设置 -->
      <SiteForm
        v-if="activeTab === 'base'"
        mode="edit"
        :initial="site"
        :php-versions="installedPhp"
        :group-options="groupChoices"
        :busy="busy"
        @submit="onSubmit"
        @cancel="router.push('/sites')"
        @reveal="revealPath"
      />

      <!-- 伪静态 -->
      <div v-else-if="activeTab === 'rewrite'" class="card">
        <div class="card-title">
          <Icon name="edit" /> 伪静态规则
          <span class="spacer" />
          <span class="tiny muted">当前引擎：{{ engineLabel }}</span>
        </div>
        <div class="form-grid">
          <div class="field full">
            <label>伪静态模板</label>
            <select :value="rewriteForm.preset" style="max-width: 320px" :disabled="rewriteLoading" @change="onRewritePresetChange">
              <option v-for="p in REWRITE_PRESETS" :key="p.id" :value="p.id">{{ p.label }}</option>
            </select>
            <span class="hint">{{ currentPreset.desc }}</span>
          </div>
          <div v-if="rewriteForm.preset !== 'none'" class="field full">
            <label>规则内容（可编辑，基于「{{ currentPreset.label }}」模板）</label>
            <textarea
              v-model="rewriteForm.custom"
              rows="12"
              class="mono"
              spellcheck="false"
              :disabled="rewriteLoading"
              placeholder="选择模板后会自动填入默认规则，可在此修改"
            />
            <span class="hint">保存后自动生效；切换 Web 引擎后请按需调整规则。</span>
          </div>
          <div v-else class="field full">
            <div class="alert alert-info">
              <Icon name="info" :size="15" />
              <div>选择 WordPress、Laravel、ThinkPHP 等模板后会自动填入对应规则，可直接修改；选择「无」则使用默认访问规则。</div>
            </div>
          </div>
        </div>
        <div class="row" style="margin-top: 16px">
          <span class="spacer" />
          <button class="btn" type="button" :disabled="rewriteSaving" @click="syncRewriteFromSite">重置</button>
          <button class="btn btn-primary" type="button" :disabled="rewriteSaving" @click="saveRewrite">
            <span v-if="rewriteSaving" class="spin" /> 保存伪静态
          </button>
        </div>
      </div>

      <!-- 高级配置 -->
      <div v-else-if="activeTab === 'advanced'" class="card">
        <div class="card-title">
          <Icon name="settings" /> 高级配置
          <span class="spacer" />
          <span class="tiny muted">保存后自动生效</span>
        </div>
        <div class="toggle-list">
          <label class="toggle-row">
            <div>
              <div class="toggle-label">错误日志</div>
              <div class="toggle-desc">记录站点运行中的错误信息</div>
            </div>
            <span class="toggle">
              <input v-model="advForm.error_log" type="checkbox" />
              <span class="track" />
              <span class="toggle-state">{{ advForm.error_log ? 'ON' : 'OFF' }}</span>
            </span>
          </label>
          <label class="toggle-row">
            <div>
              <div class="toggle-label">访问日志</div>
              <div class="toggle-desc">记录站点的访问情况</div>
            </div>
            <span class="toggle">
              <input v-model="advForm.access_log" type="checkbox" />
              <span class="track" />
              <span class="toggle-state">{{ advForm.access_log ? 'ON' : 'OFF' }}</span>
            </span>
          </label>
          <label class="toggle-row">
            <div>
              <div class="toggle-label">按天记录</div>
              <div class="toggle-desc">访问日志按天切分保存（需开启访问日志）</div>
            </div>
            <span class="toggle">
              <input v-model="advForm.log_daily" type="checkbox" />
              <span class="track" />
              <span class="toggle-state">{{ advForm.log_daily ? 'ON' : 'OFF' }}</span>
            </span>
          </label>
          <label class="toggle-row">
            <div>
              <div class="toggle-label">页面缓存</div>
              <div class="toggle-desc">静态资源（css / js / 图片 / 字体）缓存 7 天</div>
            </div>
            <span class="toggle">
              <input v-model="advForm.page_cache" type="checkbox" />
              <span class="track" />
              <span class="toggle-state">{{ advForm.page_cache ? 'ON' : 'OFF' }}</span>
            </span>
          </label>
          <label class="toggle-row">
            <div>
              <div class="toggle-label">页面压缩</div>
              <div class="toggle-desc">压缩网页内容，减少传输流量</div>
            </div>
            <span class="toggle">
              <input v-model="advForm.gzip" type="checkbox" />
              <span class="track" />
              <span class="toggle-state">{{ advForm.gzip ? 'ON' : 'OFF' }}</span>
            </span>
          </label>
          <label class="toggle-row">
            <div>
              <div class="toggle-label">目录索引</div>
              <div class="toggle-desc">没有默认首页时列出目录文件（默认关闭，更安全）</div>
            </div>
            <span class="toggle">
              <input v-model="advForm.autoindex" type="checkbox" />
              <span class="track" />
              <span class="toggle-state">{{ advForm.autoindex ? 'ON' : 'OFF' }}</span>
            </span>
          </label>
        </div>
        <div class="row" style="margin-top: 16px">
          <span class="spacer" />
          <button class="btn" type="button" :disabled="advSaving" @click="syncAdvFromSite">重置</button>
          <button class="btn btn-primary" type="button" :disabled="advSaving" @click="saveAdvanced">
            <span v-if="advSaving" class="spin" /> 保存高级配置
          </button>
        </div>
      </div>

      <!-- 配置文件 -->
      <div v-else-if="activeTab === 'config'" class="card">
        <div class="card-title">
          <Icon name="terminal" /> 站点配置文件（{{ config?.engine === 'apache' ? 'Apache' : 'Nginx' }}）
          <span class="spacer" />
          <button class="btn btn-sm" :disabled="configLoading" @click="loadConfig">
            <Icon name="refresh" :size="13" /> 刷新
          </button>
          <button class="btn btn-sm" :disabled="!config?.content" @click="copyConfig">
            <Icon name="edit" :size="13" /> 复制
          </button>
          <button
            class="btn btn-sm"
            :disabled="!config?.exists"
            title="在文件资源管理器中显示"
            @click="revealPath(config?.path ?? '')"
          >
            <Icon name="folder" :size="13" /> 在资源管理器中显示
          </button>
        </div>
        <div v-if="configLoading" class="empty"><span class="spin" /> 正在读取配置…</div>
        <template v-else-if="config">
          <div class="row-wrap" style="margin-bottom: 10px">
            <span class="mono small link-path" :title="config.exists ? '在文件资源管理器中显示' : ''" @click="config.exists && revealPath(config.path)">{{ config.path }}</span>
            <span v-if="!config.exists" class="badge badge-amber">尚未生成，以下为预览（保存设置或启用站点后写入）</span>
          </div>
          <pre v-if="config.content" class="code-view">{{ config.content }}</pre>
          <div v-else class="empty">该站点未启用或尚未生成配置文件。</div>
          <div class="tiny muted" style="margin-top: 8px">
            修改站点设置后这里会自动更新。
          </div>
        </template>
      </div>

      <!-- 日志列表 -->
      <div v-else-if="activeTab === 'logs'" class="log-layout">
        <div class="card" style="display: flex; flex-direction: column; gap: 6px; min-width: 0">
          <div class="card-title" style="margin-bottom: 2px">
            <Icon name="logs" /> 站点日志（{{ siteLogs.length }}）
            <span class="spacer" />
            <button class="btn btn-sm" :disabled="logsLoading" @click="loadLogs">
              <Icon name="refresh" :size="13" /> 刷新
            </button>
          </div>
          <div v-if="logsLoading" class="empty"><span class="spin" /> 加载中…</div>
          <template v-else-if="siteLogs.length">
            <div
              v-for="f in siteLogs"
              :key="f.path"
              class="site-log-row"
              :class="{ active: selectedLog?.path === f.path }"
              @click="selectedLog = f"
            >
              <div class="sl-main">
                <div class="mono small"><strong>{{ f.id }}</strong></div>
                <div class="tiny link-path mono" title="在文件资源管理器中显示" @click.stop="revealPath(f.path)">{{ f.path }}</div>
              </div>
              <div class="tiny muted" style="text-align: right; white-space: nowrap">
                {{ formatBytes(f.size) }}<br />{{ f.modified_at ?? '' }}
              </div>
            </div>
          </template>
          <div v-else class="empty">
            暂无日志文件。启动 Web 服务并访问站点后，这里会显示日志。
          </div>
        </div>
        <LogViewer ref="logViewer" :file="selectedLog" @cleared="afterLogClear" />
      </div>
    </template>
  </div>
</template>

<style scoped>
.site-back-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 32px;
  height: 32px;
  padding: 0;
  border-radius: 9px;
}
</style>
