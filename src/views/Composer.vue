<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import { open } from '@tauri-apps/plugin-dialog';
import Icon from '../components/Icon.vue';
import { useAppStore } from '../stores/app';
import { useComposerStore, type ComposerMode } from '../stores/composer';
import { useSitesStore } from '../stores/sites';
import { useRuntimesStore } from '../stores/runtimes';
import { errText } from '../types/models';
import { SCAFFOLD_LOG_TAG_LABELS } from '../utils/scaffoldLog';

const app = useAppStore();
const sites = useSitesStore();
const runtimes = useRuntimesStore();
const store = useComposerStore();
const route = useRoute();
const router = useRouter();

const PRESETS = [
  { label: '安装依赖', args: 'install' },
  { label: '更新依赖', args: 'update' },
  { label: '生成自动加载', args: 'dump-autoload' },
];

const selected = computed(() => sites.list.find((s) => s.id === store.siteId) ?? null);
const composerInstalled = computed(() => runtimes.list.some((r) => r.id === 'composer' && r.installed));
const showTargetPanel = computed(() => store.targetLoading || !!store.target || !!store.targetError);

const outputEl = ref<HTMLElement | null>(null);
/** 运行中尚未有本次结果时，展示当前预计/实际工作目录（不展示上一次运行的目录与耗时） */
const showRunningDir = computed(() => store.running && !!store.target?.work_dir);

// ---- 模式切换 / 表单事件 ----

function chooseMode(next: ComposerMode) {
  if (store.running || store.mode === next) return;
  store.setMode(next);
}

function onSiteChange(e: Event) {
  if (store.running) return;
  store.selectSite((e.target as HTMLSelectElement).value);
}

function onCommandInput(e: Event) {
  store.setCommand((e.target as HTMLInputElement).value);
}

/** 目录输入：350ms 防抖刷新目标解析信息（不以 v-model 直接绑定，避免每次按键都触发探测） */
let dirTimer: number | null = null;

function clearDirTimer() {
  if (dirTimer !== null) {
    window.clearTimeout(dirTimer);
    dirTimer = null;
  }
}

function flushDirRefresh() {
  clearDirTimer();
  void store.refreshTargetInfo();
}

function onDirInput(e: Event) {
  const value = (e.target as HTMLInputElement).value;
  store.setDirPath(value);
  clearDirTimer();
  dirTimer = window.setTimeout(() => {
    dirTimer = null;
    void store.refreshTargetInfo();
  }, 350);
}

function onDirBlur() {
  // 失焦时若有尚未触发的防抖刷新，立即 flush，避免面板停留在旧结果
  if (dirTimer !== null) flushDirRefresh();
}

async function browseDir() {
  if (store.running) return;
  try {
    const picked = await open({ directory: true, multiple: false, title: '选择 Composer 工作目录' });
    if (typeof picked !== 'string' || !picked) return;
    clearDirTimer();
    store.setDirPath(picked);
    await store.refreshTargetInfo();
  } catch (e) {
    app.toast('error', '选择目录失败', errText(e));
  }
}

function run() {
  if (store.running || !store.canRun) return;
  void store.run();
}

// ---- 实时输出自动滚动 ----
// 同时监听行数与末行：store 将输出截断到上限后行数不再增长，但末行仍会变化，保证持续跟随到底部
watch(
  () => [store.lines.length, store.lines[store.lines.length - 1]?.text] as const,
  async () => {
    await nextTick();
    const el = outputEl.value;
    if (el) el.scrollTop = el.scrollHeight;
  },
);

// ---- 生命周期 ----

onMounted(async () => {
  await store.init();
  await Promise.all([sites.refresh(), runtimes.refresh()]);

  const qDir = typeof route.query.dir === 'string' ? route.query.dir : '';
  const qSite = typeof route.query.site === 'string' ? route.query.site : '';
  const qMode = typeof route.query.mode === 'string' ? route.query.mode : '';

  // 入口参数：?dir=... 进入「当前目录执行」并填入目录；?mode=dir 仅切换到目录模式（沿用上次目录或等待输入）
  if (qDir.trim()) {
    if (store.mode !== 'dir') store.setMode('dir');
    store.setDirPath(qDir);
  } else if (qMode === 'dir' && store.mode !== 'dir') {
    store.setMode('dir');
  } else if (qMode === 'project' && store.mode !== 'project') {
    store.setMode('project');
  }

  // 目标项目：?site= 合法则切回项目模式并选中（兼容站点/CLI 项目页的「运行 Composer」入口）；
  // 否则在当前未选中 / 已失效时回退到默认站点。
  // 即使处于目录模式也保留 siteId，便于切回「选择目标项目」时直接可用。
  if (qSite && sites.list.some((s) => s.id === qSite)) {
    if (!qDir.trim() && qMode !== 'dir' && store.mode !== 'project') store.setMode('project');
    store.selectSite(qSite);
  } else if (!store.siteId || !sites.list.some((s) => s.id === store.siteId)) {
    const fallback = sites.list.find((s) => s.id !== '__phpmyadmin')?.id ?? sites.list[0]?.id ?? '';
    if (fallback !== store.siteId) store.selectSite(fallback);
  }

  // 确保当前模式下的目标解析信息与输入一致
  await store.refreshTargetInfo();
});

onBeforeUnmount(() => {
  clearDirTimer();
});
</script>

<template>
  <div class="page">
    <div class="page-head">
      <div>
        <p>
          选择目标项目执行 Composer，或在任意目录直接执行 Composer 命令（安装依赖、更新、生成自动加载等），实时查看输出；自动定位包含
          composer.json 的项目根目录。
        </p>
      </div>
    </div>

    <div v-if="!composerInstalled" class="alert alert-warn">
      <Icon name="warning" :size="16" />
      <div style="flex: 1">尚未安装 Composer，请先到「运行时 → 工具」安装 Composer。</div>
      <button type="button" class="btn btn-sm btn-primary" @click="router.push('/runtimes')">去安装</button>
    </div>

    <div class="card">
      <div class="card-title composer-head">
        <Icon name="terminal" /> 运行 Composer
        <span class="spacer" />
        <div class="seg composer-mode" role="radiogroup" aria-label="Composer 执行模式">
          <button
            type="button"
            class="seg-btn"
            role="radio"
            :aria-checked="store.mode === 'project'"
            :class="{ active: store.mode === 'project' }"
            :disabled="store.running"
            @click="chooseMode('project')"
          >
            选择目标项目
          </button>
          <button
            type="button"
            class="seg-btn"
            role="radio"
            :aria-checked="store.mode === 'dir'"
            :class="{ active: store.mode === 'dir' }"
            :disabled="store.running"
            @click="chooseMode('dir')"
          >
            当前目录执行
          </button>
        </div>
      </div>

      <div class="composer-form">
        <!-- 目标区域：模式一（站点 / CLI 项目）或模式二（任意工作目录） -->
        <div class="composer-target">
          <div v-if="store.mode === 'project'" class="field">
            <label for="composer-site">目标项目</label>
            <select id="composer-site" :value="store.siteId" :disabled="store.running" @change="onSiteChange">
              <option v-if="!sites.webSites.length && !sites.cliSites.length" value="" disabled>暂无可选项目</option>
              <optgroup v-if="sites.webSites.length" label="站点">
                <option v-for="s in sites.webSites" :key="s.id" :value="s.id">{{ s.name }}（{{ s.id }}）</option>
              </optgroup>
              <optgroup v-if="sites.cliSites.length" label="CLI 项目">
                <option v-for="s in sites.cliSites" :key="s.id" :value="s.id">{{ s.name }}（{{ s.id }}）</option>
              </optgroup>
            </select>
            <span v-if="selected" class="hint break mono">{{ selected.root }}</span>
            <span class="hint">若所选目录是 public 等子目录，会自动向上定位到包含 composer.json 的项目根目录。</span>
          </div>

          <div v-else class="field">
            <label for="composer-dir">工作目录</label>
            <div class="row-wrap">
              <input
                id="composer-dir"
                type="text"
                :value="store.dirPath"
                placeholder="输入或选择目录（绝对路径，如 D:\www\my-project）"
                autocomplete="off"
                spellcheck="false"
                :disabled="store.running"
                @input="onDirInput"
                @blur="onDirBlur"
                @keyup.enter="flushDirRefresh"
              />
              <button type="button" class="btn" :disabled="store.running" @click="browseDir">
                <Icon name="folder" :size="13" /> 选择目录
              </button>
            </div>
            <span class="hint">
              不依赖已选择的目标项目，可直接在任意目录执行 install / init / create-project 等命令；若当前目录是项目子目录会自动定位到项目根目录。
            </span>
          </div>

          <!-- 目标解析结果面板（两种模式共用；store.target 已保证与当前输入匹配） -->
          <div v-if="showTargetPanel" class="target-panel">
            <div v-if="store.targetLoading" class="target-loading small muted">
              <span class="spin" /> 正在检测工作目录与 composer.json…
            </div>
            <div v-else-if="store.targetError" class="alert alert-error" style="margin: 0">{{ store.targetError }}</div>
            <template v-else-if="store.target">
              <div class="target-main">
                <span class="small muted">实际工作目录</span>
                <span class="mono break target-path">{{ store.target.work_dir }}</span>
              </div>
              <div class="target-badges">
                <span v-if="store.target.auto_located" class="badge badge-blue">已自动定位</span>
                <span v-if="store.target.dir_exists === false" class="badge badge-red">目录不存在</span>
                <span v-else-if="store.target.has_composer_json" class="badge badge-green">已找到 composer.json</span>
                <span v-else class="badge badge-amber">未找到 composer.json</span>
                <span v-if="store.target.php_version" class="badge">PHP {{ store.target.php_version }}</span>
                <span v-else class="badge badge-red">未安装 PHP</span>
              </div>
              <div
                v-if="store.target.auto_located && store.target.input_dir !== store.target.work_dir"
                class="tiny muted break"
              >
                已从 {{ store.target.input_dir }} 向上定位到包含 composer.json 的项目根目录
              </div>
              <div v-if="store.target.dir_exists === false" class="tiny muted">
                目录不存在，请检查路径或重新选择。
              </div>
              <div v-else-if="!store.target.has_composer_json" class="tiny muted">
                当前目录及上级目录未找到 composer.json；init / create-project / --version 等命令仍可执行，install / update 等命令可能失败。
              </div>
            </template>
          </div>
        </div>

        <!-- 命令区域（两种模式共用） -->
        <div class="field">
          <label for="composer-command">命令</label>
          <div class="row-wrap">
            <input
              id="composer-command"
              type="text"
              :value="store.command"
              placeholder="输入 Composer 参数（如 install、require vendor/package）"
              autocomplete="off"
              spellcheck="false"
              :disabled="store.running"
              @input="onCommandInput"
              @keyup.enter="run"
            />
            <button type="button" class="btn btn-primary" :disabled="store.running || !store.canRun" @click="run">
              <span v-if="store.running" class="spin" /><Icon v-else name="play" :size="13" /> 运行
            </button>
          </div>
          <div class="row-wrap composer-presets">
            <button
              v-for="p in PRESETS"
              :key="p.args"
              type="button"
              class="btn btn-sm"
              :class="{ active: store.command === p.args }"
              :disabled="store.running"
              @click="store.usePreset(p.args)"
            >
              {{ p.label }}（{{ p.args }}）
            </button>
          </div>
        </div>
      </div>
    </div>

    <div class="card">
      <div class="card-title composer-head">
        <Icon name="logs" /> 实时输出
        <span class="spacer" />
        <span v-if="store.running" class="tiny muted"><span class="spin" /> 正在运行…</span>
        <span
          v-else-if="store.resultCode !== null"
          class="badge"
          :class="store.resultCode === 0 ? 'badge-green' : 'badge-red'"
        >
          {{ store.resultCode === 0 ? '执行成功 · 退出码 0' : `执行失败 · 退出码 ${store.resultCode}` }}
        </span>
        <button
          type="button"
          class="btn btn-sm"
          :disabled="store.running || (!store.lines.length && !store.resultTail)"
          @click="store.clearOutput()"
        >
          <Icon name="trash" :size="12" /> 清空
        </button>
      </div>

      <div v-if="showRunningDir" class="tiny muted break output-meta">
        工作目录：<span class="mono">{{ store.target?.work_dir }}</span>
      </div>
      <div v-else-if="!store.running && store.lastRunDir" class="tiny muted break output-meta">
        工作目录：<span class="mono">{{ store.lastRunDir }}</span><span v-if="store.lastRunAutoLocated">（已自动定位）</span><span v-if="store.lastDurationMs !== null"> · 耗时 {{ (store.lastDurationMs / 1000).toFixed(1) }} s</span>
      </div>

      <div
        ref="outputEl"
        class="composer-console"
        role="log"
        aria-live="polite"
      >
        <template v-if="store.lines.length">
          <div
            v-for="(l, i) in store.lines"
            :key="i"
            class="composer-log-line"
            :class="{ 'is-bad': l.tag === 'error' || l.tag === 'fail' }"
          >
            <span class="composer-log-tag" :class="`tag-${l.tag}`" :data-tag="l.tag">{{ SCAFFOLD_LOG_TAG_LABELS[l.tag] || 'INFO' }}</span>
            <span class="composer-log-text">{{ l.text }}</span>
          </div>
        </template>
        <span v-else class="composer-log-empty">{{ store.running ? '正在运行…' : '运行后在此查看输出' }}</span>
      </div>

      <details v-if="store.resultTail" style="margin-top: 10px">
        <summary class="small muted" style="cursor: pointer">查看输出摘要</summary>
        <pre class="log-viewer" style="margin-top: 6px; min-height: 80px; max-height: 200px">{{ store.resultTail }}</pre>
      </details>
    </div>
  </div>
</template>

<style scoped>
.composer-form {
  display: grid;
  grid-template-columns: minmax(260px, 1fr) minmax(0, 1.6fr);
  gap: 14px;
  align-items: start;
}
.composer-form input {
  flex: 1;
  min-width: 200px;
}
.composer-target {
  min-width: 0;
}
.composer-presets {
  margin-top: 8px;
}
.composer-presets .btn.active {
  border-color: var(--primary);
  background: var(--primary-soft);
  color: var(--primary);
  font-weight: 600;
}

/* 卡片标题：窄屏时右侧模式切换可换行 */
.composer-head {
  flex-wrap: wrap;
  row-gap: 8px;
}
.composer-mode .seg-btn {
  padding: 4px 11px;
  font-size: 12.5px;
  line-height: 1.5;
}

/* 目标解析结果面板（仅用主题变量，深色主题自动适配） */
.target-panel {
  margin-top: 10px;
  padding: 10px 12px;
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  background: var(--panel-2);
  display: flex;
  flex-direction: column;
  gap: 6px;
  min-width: 0;
  font-size: 12.5px;
  color: var(--text);
}
.target-loading {
  display: flex;
  align-items: center;
  gap: 8px;
  line-height: 1.5;
}
.target-main {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}
.target-path {
  color: var(--text);
  line-height: 1.5;
}
.target-badges {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

.output-meta {
  margin-bottom: 6px;
  line-height: 1.5;
}

/* 结构化实时输出：保留终端深色底，每行 = 英文语义标签 + 原文（不再把 stderr 一律标成 [err]） */
.composer-console {
  min-height: 220px;
  max-height: 420px;
  overflow: auto;
  padding: 12px 14px;
  border-radius: var(--radius-sm);
  background: #0f172a;
  color: #e2e8f0;
  font-family: var(--mono);
  font-size: 12px;
  line-height: 1.55;
  white-space: pre-wrap;
  word-break: break-word;
}
.composer-log-line {
  display: flex;
  align-items: flex-start;
  gap: 8px;
  white-space: pre-wrap;
  word-break: break-word;
}
.composer-log-line + .composer-log-line {
  margin-top: 2px;
}
.composer-log-tag {
  flex: none;
  display: inline-block;
  min-width: 34px;
  padding: 0 6px;
  border-radius: 4px;
  font-size: 11px;
  font-weight: 600;
  line-height: 18px;
  letter-spacing: 0.02em;
  text-align: center;
  white-space: nowrap;
  background: rgba(148, 163, 184, 0.18);
  color: #cbd5e1;
}
.composer-log-tag.tag-progress {
  background: rgba(59, 130, 246, 0.24);
  color: #93c5fd;
}
.composer-log-tag.tag-download {
  background: rgba(34, 211, 238, 0.16);
  color: #67e8f9;
}
.composer-log-tag.tag-install,
.composer-log-tag.tag-config {
  background: rgba(139, 92, 246, 0.22);
  color: #c4b5fd;
}
.composer-log-tag.tag-success {
  background: rgba(34, 197, 94, 0.18);
  color: #86efac;
}
.composer-log-tag.tag-warn {
  background: rgba(245, 158, 11, 0.2);
  color: #fcd34d;
}
.composer-log-tag.tag-error {
  background: rgba(239, 68, 68, 0.2);
  color: #fca5a5;
}
.composer-log-tag.tag-fail {
  background: #b91c1c;
  color: #ffffff;
  font-weight: 700;
}
.composer-log-text {
  flex: 1;
  min-width: 0;
  white-space: pre-wrap;
  word-break: break-word;
  overflow-wrap: anywhere;
}
.composer-log-line.is-bad .composer-log-text {
  color: #fecaca;
}
.composer-log-empty {
  color: #94a3b8;
}

@media (max-width: 960px) {
  .composer-form {
    grid-template-columns: 1fr;
  }
}
</style>
