<script setup lang="ts">
import { computed, nextTick, onMounted, ref, watch } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import Icon from '../components/Icon.vue';
import { api } from '../api/ipc';
import { useScaffoldStore } from '../stores/scaffold';
import { useAppStore } from '../stores/app';
import { useSitesStore } from '../stores/sites';
import { useServicesStore } from '../stores/services';
import { useRuntimesStore } from '../stores/runtimes';
import { confirmAction } from '../utils/confirm';
import { SCAFFOLD_LOG_TAG_LABELS, formatLogLine } from '../utils/scaffoldLog';
import {
  SCAFFOLD_MIRRORS,
  SCAFFOLD_PHASES,
  SCAFFOLD_PHASE_LABELS,
  cliId,
  errText,
  procKey,
  type FrameworkSpec,
  type PhpVersion,
  type ScaffoldIssue,
} from '../types/models';

const app = useAppStore();
const scaffold = useScaffoldStore();
const sites = useSitesStore();
const services = useServicesStore();
const runtimes = useRuntimesStore();
const route = useRoute();
const router = useRouter();

const form = scaffold.form;

const phpVersions = ref<PhpVersion[]>([]);
const installedPhp = computed(() =>
  phpVersions.value.filter((p) => p.installed).map((p) => p.version),
);
const installedDbs = computed(() => {
  const set = new Set<string>();
  for (const r of runtimes.list) {
    if (r.installed && (r.id === 'mysql' || r.id === 'mariadb')) set.add(r.id);
  }
  return set;
});

const isWeb = computed(() => !scaffold.selectedSpec || scaffold.selectedSpec.kind === 'web');
const supportsDb = computed(() => !!scaffold.selectedSpec?.supports_database);

// ---- 步骤导航 ----
function goStep(n: number) {
  if (scaffold.creating) return;
  const target = Math.min(3, Math.max(1, n)) as 1 | 2 | 3;
  if (target === 3) {
    scaffold.step = 3;
    void runPreflightNow();
    return;
  }
  scaffold.step = target;
}

function prevStep() {
  if (scaffold.step > 1) goStep(scaffold.step - 1);
}

// ---- 框架卡片键盘交互 ----
function onCardKey(e: KeyboardEvent, idx: number, id: string) {
  const list = scaffold.catalog;
  if (!list.length) return;
  if (['ArrowRight', 'ArrowDown'].includes(e.key)) {
    e.preventDefault();
    const next = list[(idx + 1) % list.length];
    scaffold.selectFramework(next.id);
    focusCard((idx + 1) % list.length);
  } else if (['ArrowLeft', 'ArrowUp'].includes(e.key)) {
    e.preventDefault();
    const prev = list[(idx - 1 + list.length) % list.length];
    scaffold.selectFramework(prev.id);
    focusCard((idx - 1 + list.length) % list.length);
  } else if (e.key === 'Enter' || e.key === ' ') {
    e.preventDefault();
    scaffold.selectFramework(id);
    if (form.framework === id && e.key === 'Enter') goStep(2);
  }
}
function focusCard(idx: number) {
  nextTick(() => {
    const el = document.getElementById(`sc-card-${idx}`);
    el?.focus();
  });
}

// ---- 表单联动与本地校验 ----
watch(
  () => form.name,
  () => {
    scaffold.syncDerivedFields();
    scaffold.markPreflightStale();
  },
);
watch(
  () => form.slug,
  () => {
    scaffold.syncDerivedFields();
    scaffold.markPreflightStale();
  },
);
watch(
  () => [
    form.addressMode,
    form.host,
    form.listenPort,
    form.phpVersion,
    form.parentDir,
    form.group,
    form.createDatabase,
    form.dbEngine,
    form.dbName,
    form.mirror,
  ],
  () => scaffold.markPreflightStale(),
);

const nameError = computed(() => {
  const n = form.name.trim();
  if (!n) return '请填写项目名称';
  if ([...n].length > 40) return '项目名称最多 40 个字符';
  return '';
});
const slugError = computed(() => {
  if (!form.slugTouched) return '';
  const s = form.slug.trim();
  if (!/^[a-z0-9][a-z0-9-]{0,63}$/.test(s)) return '项目标识需以小写字母或数字开头，只能包含小写字母、数字和连字符（1–64 位）';
  return '';
});
const hostError = computed(() => {
  if (!isWeb.value || form.addressMode !== 'hosts') return '';
  const h = (form.hostTouched ? form.host : `${form.slug || 'my-app'}.test`).trim().toLowerCase();
  if (!h) return '请填写域名';
  const ok = h === 'localhost' || /^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\.[a-z0-9-]+)+$/.test(h);
  return ok ? '' : '域名不合法，例如 myapp.test';
});
const portError = computed(() => {
  const needPort = !isWeb.value || form.addressMode === 'port';
  if (!needPort) return '';
  // 输入框保持字符串模型（type=text + inputmode=numeric），避免 Vue 对 number 输入自动转 Number 后 .trim() 报错
  const raw = String(form.listenPort ?? '').trim();
  if (!raw) return '';
  if (!/^\d+$/.test(raw)) return '端口需为数字';
  const n = Number(raw);
  if (n < 1024 || n > 65535) return '端口需在 1024–65535 之间';
  return '';
});
const phpError = computed(() => {
  if (!form.phpVersion) return '请选择 PHP 版本';
  return '';
});
const step2Error = computed(() => nameError.value || slugError.value || hostError.value || portError.value || phpError.value);
const hostPreview = computed(() => (form.hostTouched ? form.host.trim().toLowerCase() : `${form.slug || 'my-app'}.test`));
const targetPreview = computed(() => {
  const parent = (form.parentDir || scaffold.defaultParentDir || '').replace(/[\\/]+$/, '');
  return parent ? `${parent}\\${form.slug || 'my-app'}` : form.slug || 'my-app';
});
const mirrorDesc = computed(() => SCAFFOLD_MIRRORS.find((m) => m.id === form.mirror)?.desc ?? '');

// ---- 预检 ----
let preflightTimer: number | null = null;
async function runPreflightNow() {
  if (preflightTimer != null) {
    window.clearTimeout(preflightTimer);
    preflightTimer = null;
  }
  await scaffold.runPreflight();
}
watch(
  () => scaffold.preflightStale,
  (stale) => {
    if (!stale || scaffold.step !== 3 || scaffold.phase === 'creating' || scaffold.phase === 'preflighting') return;
    if (preflightTimer != null) window.clearTimeout(preflightTimer);
    preflightTimer = window.setTimeout(() => {
      preflightTimer = null;
      if (scaffold.step === 3 && scaffold.phase === 'ready') void scaffold.runPreflight();
    }, 350);
  },
);

const errors = computed<ScaffoldIssue[]>(
  () => (scaffold.preflight?.issues ?? []).filter((i) => i.level === 'error'),
);
const warnings = computed<ScaffoldIssue[]>(
  () => (scaffold.preflight?.issues ?? []).filter((i) => i.level === 'warning'),
);
const passedChecks = computed(() => (scaffold.preflight?.checks ?? []).filter((c) => c.ok));
const resultBanner = computed(() => {
  if (!scaffold.preflight) return { cls: '', text: '' };
  if (errors.value.length) {
    return { cls: 'alert-error', text: `有 ${errors.value.length} 项需要处理，处理后才能创建` };
  }
  if (warnings.value.length) {
    return { cls: 'alert-warn', text: `可以创建，但有 ${warnings.value.length} 项提示` };
  }
  return { cls: 'alert-success', text: '预检通过，可以开始创建' };
});

// ---- 修复动作 ----
const fixing = ref<string | null>(null);
function fixKey(issue: ScaffoldIssue, idx: number): string {
  return `${issue.code}:${idx}`;
}
function fixLabel(issue: ScaffoldIssue): string {
  const f = issue.fix;
  if (!f) return '';
  if (f.type === 'install_runtime') {
    if (f.id === 'php') return `安装 PHP ${f.version ?? ''}`.trim();
    if (f.id === 'composer') return '安装 Composer';
    if (f.id === 'mysql') return '安装 MySQL';
    if (f.id === 'mariadb') return '安装 MariaDB';
    return `安装 ${f.id}`;
  }
  if (f.type === 'enable_extension') return `启用扩展 ${f.ext}`;
  if (f.type === 'start_database') return `启动 ${f.engine === 'mariadb' ? 'MariaDB' : 'MySQL'}`;
  if (f.type === 'open_runtimes') return '前往运行时';
  return '处理';
}
async function doFix(issue: ScaffoldIssue, idx: number) {
  const f = issue.fix;
  if (!f) return;
  const key = fixKey(issue, idx);
  if (fixing.value) return;
  try {
    if (f.type === 'open_runtimes') {
      await router.push('/runtimes');
      return;
    }
    fixing.value = key;
    if (f.type === 'install_runtime') {
      await runtimes.refresh();
      let version = f.version;
      if (!version && f.id !== 'php') {
        const row = runtimes.list.find((r) => r.id === f.id && !r.installed);
        version = row ? row.version : null;
      }
      await api.runtimeInstall(f.id, version);
      await runtimes.refresh();
      app.toast('success', '已开始安装', `${f.id}${version ? ' ' + version : ''}，完成后会自动重新预检`);
      await waitRuntimeInstalled(f.id, version);
    } else if (f.type === 'enable_extension') {
      await api.phpToggleExtension(f.version, f.ext, true);
      app.toast('success', `已启用扩展 ${f.ext}`);
    } else if (f.type === 'start_database') {
      await services.start(f.engine === 'mariadb' ? 'mariadb' : 'mysql');
      await services.refresh();
      app.toast('success', '数据库已启动');
    }
    await runPreflightNow();
  } catch (e) {
    app.toast('error', '处理失败', errText(e));
  } finally {
    fixing.value = null;
  }
}

/** 等待运行时安装结束（安装为异步任务，通过轮询状态等待完成/失败）。 */
async function waitRuntimeInstalled(id: string, version: string | null) {
  const deadline = Date.now() + 30 * 60 * 1000;
  // 给后端一点时间把 installing 标志置位
  await new Promise((r) => window.setTimeout(r, 600));
  while (Date.now() < deadline) {
    await runtimes.refresh();
    const row = runtimes.list.find(
      (r) => r.id === id && (version == null || r.version === version),
    );
    if (row && !row.installing) {
      if (row.installed) return;
      // 安装失败（installing 结束但未安装）：停止等待，由重新预检给出原因
      return;
    }
    await new Promise((r) => window.setTimeout(r, 1200));
  }
}

// ---- 执行 ----
const consoleEl = ref<HTMLElement | null>(null);
const followLog = ref(true);
const lastRealPhase = ref('prepare');
const PHASE_IDS = SCAFFOLD_PHASES.map((p) => p.id);
watch(
  () => scaffold.progressPhase,
  (v) => {
    if (PHASE_IDS.includes(v)) lastRealPhase.value = v;
  },
  { immediate: true },
);
watch(
  () => scaffold.logs.length,
  async () => {
    if (!followLog.value) return;
    await nextTick();
    const el = consoleEl.value;
    if (el) el.scrollTop = el.scrollHeight;
  },
);
function onConsoleScroll() {
  const el = consoleEl.value;
  if (!el) return;
  followLog.value = el.scrollHeight - el.scrollTop - el.clientHeight < 24;
}
function jumpToLatest() {
  followLog.value = true;
  const el = consoleEl.value;
  if (el) el.scrollTop = el.scrollHeight;
}

// 是否展示「创建数据库」阶段：优先用预检规范化结果；预检为空（如刷新后从任务快照恢复）时
// 回退到当前任务快照 request 的 create_database，再退到报告里是否带数据库结果。
const showDbPhase = computed(() => {
  const pre = scaffold.preflight;
  if (pre) return !!pre.normalized.create_database;
  if (scaffold.taskRequest) return !!scaffold.taskRequest.create_database;
  return !!scaffold.report?.database;
});
const timelinePhases = computed(() =>
  SCAFFOLD_PHASES.filter((p) => p.id !== 'database' || showDbPhase.value),
);
const activePhaseId = computed(() => {
  const p = scaffold.progressPhase;
  if (PHASE_IDS.includes(p)) return p;
  if (p === 'done') return 'finalize';
  return lastRealPhase.value;
});
function phaseStatus(id: string): 'done' | 'active' | 'failed' | 'pending' {
  const list = timelinePhases.value.map((p) => p.id);
  const active = activePhaseId.value;
  const ai = list.indexOf(active);
  const i = list.indexOf(id);
  if (scaffold.progressPhase === 'done') return 'done';
  if (scaffold.progressPhase === 'failed' || scaffold.progressPhase === 'cancelled') {
    if (i < ai) return 'done';
    if (i === ai) return 'failed';
    return 'pending';
  }
  if (i < ai) return 'done';
  if (i === ai) return 'active';
  return 'pending';
}
const canCancel = computed(() => {
  if (!scaffold.creating) return false;
  return !['promote', 'register', 'finalize'].includes(activePhaseId.value);
});
const elapsedText = computed(() => fmtElapsed(scaffold.elapsed));
function fmtElapsed(sec: number): string {
  const s = Math.max(0, Math.floor(sec));
  const m = Math.floor(s / 60);
  return `${String(m).padStart(2, '0')}:${String(s % 60).padStart(2, '0')}`;
}

async function startCreate() {
  if (scaffold.phase !== 'ready' || !scaffold.preflight?.ok) return;
  await scaffold.create();
}

async function cancelCreate() {
  const ok = await confirmAction(
    '取消创建？将停止当前下载/安装并清理临时目录，不会创建站点或项目。',
    { title: '取消创建', okLabel: '取消创建', cancelLabel: '继续创建', kind: 'warning' },
  );
  if (!ok) return;
  await scaffold.cancel();
}

// ---- 结果面板 ----
const resultKind = computed(() => scaffold.phase);
const reportSite = computed(() => scaffold.report?.site ?? null);
const cliProcId = computed(() => (reportSite.value ? cliId(reportSite.value.id) : null));
const cliStatus = computed(() => {
  const id = cliProcId.value;
  if (!id) return 'stopped';
  return services.byKey[procKey(id)]?.state ?? 'stopped';
});
const cliStarting = ref(false);
async function startCliProject() {
  const site = reportSite.value;
  if (!site || cliStarting.value) return;
  cliStarting.value = true;
  try {
    await services.start(cliId(site.id));
    await services.refresh();
    const st = cliStatus.value;
    if (st === 'running') app.toast('success', '项目已启动', `http://127.0.0.1:${site.listen_port}`);
    else app.toast('warn', '项目已启动但尚未就绪', '请查看 CLI 项目日志');
  } catch (e) {
    app.toast('error', '启动项目失败', errText(e));
  } finally {
    cliStarting.value = false;
  }
}

const failedPhaseLabel = computed(() => {
  const p = scaffold.report?.failed_phase;
  return p ? (SCAFFOLD_PHASE_LABELS[p] ?? p) : '';
});
// 日志纯文本（含 `[标签]` 前缀）：用于「复制日志」「复制错误信息」与结果面板的 <pre>
const logText = computed(() => {
  const evLogs = scaffold.logs.map(formatLogLine).join('\n');
  const tail = scaffold.report?.log_tail ?? '';
  if (!evLogs) return tail;
  if (!tail) return evLogs;
  // 与报告尾部去重：比较最后一行的原始文本（不带标签前缀）
  const lastEv = scaffold.logs[scaffold.logs.length - 1]?.text ?? '';
  const tailLines = tail.split('\n');
  const lastTail = tailLines[tailLines.length - 1] ?? '';
  if (lastEv === lastTail) return evLogs;
  return `${evLogs}\n${tail}`;
});
const resultWarnings = computed(() => {
  const r = scaffold.report;
  if (!r) return [];
  const list = [...(r.warnings ?? [])];
  if (r.cleanup_note) list.push(r.cleanup_note);
  return list;
});
const retryMirror = ref('auto');
watch(
  () => scaffold.phase,
  (p) => {
    if (p === 'failed') {
      const cur = form.mirror || 'auto';
      retryMirror.value = cur === 'auto' ? 'official' : 'auto';
    }
    if (p === 'succeeded' || p === 'partial') followLog.value = true;
  },
);
async function retryWithMirror() {
  form.mirror = retryMirror.value;
  scaffold.markMirrorTouched();
  scaffold.markPreflightStale();
  await scaffold.create();
}
async function retryCurrent() {
  await scaffold.create();
}

async function copyText(text: string, label: string) {
  try {
    await navigator.clipboard.writeText(text);
    app.toast('success', label);
  } catch {
    app.toast('warn', '复制失败', '请手动选择文本复制');
  }
}
const errorCopyText = computed(() => {
  const r = scaffold.report;
  const lines = [
    `时间：${new Date().toLocaleString()}`,
    `框架：${r?.framework_name || form.framework}`,
    `失败阶段：${failedPhaseLabel.value || '-'}`,
    `信息：${r?.message || scaffold.failureMessage || '-'}`,
  ];
  if (form.name) lines.push(`项目名称：${form.name}`);
  if (r?.attempts?.length) {
    lines.push('镜像尝试：');
    for (const a of r.attempts) lines.push(`- ${a.name}：${a.ok ? '成功' : a.message || '失败'}`);
  }
  const tail = (logText.value || '').split('\n').slice(-50);
  if (tail.length) lines.push('日志尾部：', ...tail);
  return lines.join('\n');
});

// ---- 其它交互 ----
async function revealProject(p?: string | null) {
  const path = p || scaffold.report?.root || reportSite.value?.root || '';
  if (!path) return;
  try {
    await api.appRevealPath(path);
  } catch (e) {
    app.toast('error', '无法打开目录', errText(e));
  }
}
async function openSite(url?: string | null) {
  const site = reportSite.value;
  try {
    if (site) {
      await sites.openUrl(site.id);
    } else if (url) {
      await api.appOpenUrl(url);
    }
  } catch (e) {
    app.toast('error', '无法打开浏览器', errText(e));
  }
}
function goSiteDetail() {
  if (reportSite.value) void router.push(`/sites/${reportSite.value.id}`);
}
function goNewSite() {
  void router.push('/sites/new');
}
function goProjects() {
  void router.push('/projects');
}
function goRuntimes() {
  void router.push('/runtimes');
}
function again() {
  scaffold.resetForNew();
}

// ---- 入口参数（?framework=webman 预选框架；?new=1 开启新向导）----
function applyEntryQuery() {
  if (route.path !== '/create') return;
  const q = typeof route.query.framework === 'string' ? route.query.framework : '';
  // 带 framework（CLI 项目页入口）或 new=1（站点页入口）表示开启新向导：清空上次结果并重新开始
  if ((q || route.query.new === '1') && !scaffold.creating) {
    scaffold.resetForNew();
  }
  if (q && scaffold.catalog.some((f) => f.id === q)) {
    scaffold.selectFramework(q);
    scaffold.step = 2;
  }
}
watch(
  () => route.fullPath,
  () => {
    // 同一路由组件复用（/create → /create?framework=webman）时仍需响应入口参数
    if (route.path === '/create' && !scaffold.creating) applyEntryQuery();
  },
);

// ---- 生命周期 ----
onMounted(async () => {
  await scaffold.ensureReady();
  try {
    phpVersions.value = await api.phpListVersions();
    const inst = installedPhp.value;
    if (inst.length && !inst.includes(form.phpVersion)) {
      form.phpVersion = inst[inst.length - 1];
    }
  } catch {
    /* 读取失败时由预检给出提示 */
  }
  try {
    await runtimes.refresh();
  } catch {
    /* ignore */
  }
  const hasEntry = typeof route.query.framework === 'string' || route.query.new === '1';
  if (hasEntry) applyEntryQuery();
  if (!hasEntry) {
    await scaffold.restoreTask();
    // 仅在「创建进行中」或「仍停留在结果态（成功/部分成功/失败/已取消）」时回到第 3 步；
    // 用户已点「返回修改」回到第 2 步（phase=ready）后再次进入本页，应保持在编辑步骤而非跳回预检/执行页。
    const terminal = ['succeeded', 'partial', 'failed', 'cancelled'].includes(scaffold.phase);
    if (scaffold.creating || terminal) scaffold.step = 3;
  }
});

function pickDb(engine: '' | 'mysql' | 'mariadb') {
  form.dbEngine = engine;
}
function frameworkBadge(spec: FrameworkSpec): string {
  return spec.kind === 'cli' ? 'CLI 项目' : 'Web 站点';
}
function phpLabel(ver: string): string {
  const recommended = app.settings?.default_php === ver;
  return `PHP ${ver}${recommended ? '（默认推荐）' : ''}`;
}
</script>

<template>
  <div class="page sc-page">
    <div class="page-head">
      <div>
        <p>选择框架，填写项目名称与访问方式，自动完成依赖安装、站点登记与数据库配置。</p>
      </div>
      <span class="spacer" />
      <button class="btn btn-sm" type="button" @click="goRuntimes">
        <Icon name="runtimes" :size="13" /> 运行时
      </button>
    </div>

    <!-- 步骤条 -->
    <ol v-if="!scaffold.creating && !['succeeded', 'partial', 'failed', 'cancelled'].includes(scaffold.phase)" class="sc-steps">
      <li
        v-for="(label, i) in ['选择框架', '项目设置', '预检与执行']"
        :key="label"
        class="sc-step"
        :class="{ active: scaffold.step === i + 1, done: scaffold.step > i + 1 }"
        :aria-current="scaffold.step === i + 1 ? 'step' : undefined"
      >
        <button
          type="button"
          class="sc-step-btn"
          :disabled="i + 1 > scaffold.step || scaffold.phase === 'preflighting'"
          @click="goStep(i + 1)"
        >
          <span class="sc-step-num">
            <Icon v-if="scaffold.step > i + 1" name="check" :size="12" />
            <template v-else>{{ i + 1 }}</template>
          </span>
          <span>{{ label }}</span>
        </button>
        <span v-if="i < 2" class="sc-step-line" aria-hidden="true" />
      </li>
    </ol>

    <!-- Step 1：选择框架 -->
    <section v-if="scaffold.step === 1 && !scaffold.creating" class="card">
      <div class="card-title"><Icon name="plus" /> 选择框架</div>
      <div v-if="scaffold.catalogLoading" class="sc-card-grid">
        <div v-for="i in 3" :key="i" class="sc-frame-card sc-skeleton" />
      </div>
      <div v-else-if="scaffold.catalogError" class="alert alert-error">
        <Icon name="warning" :size="16" />
        <div style="flex: 1">无法读取框架列表：{{ scaffold.catalogError }}</div>
        <button class="btn btn-sm" type="button" @click="scaffold.loadCatalog()">重试</button>
      </div>
      <template v-else>
        <div class="sc-card-grid" role="radiogroup" aria-label="选择框架">
          <button
            v-for="(spec, idx) in scaffold.catalog"
            :id="`sc-card-${idx}`"
            :key="spec.id"
            type="button"
            role="radio"
            :aria-checked="form.framework === spec.id"
            class="sc-frame-card"
            :class="{ selected: form.framework === spec.id }"
            @click="scaffold.selectFramework(spec.id)"
            @dblclick="scaffold.selectFramework(spec.id); goStep(2)"
            @keydown="onCardKey($event, idx, spec.id)"
          >
            <div class="sc-frame-head">
              <strong>{{ spec.name }}</strong>
              <span class="badge" :class="spec.kind === 'cli' ? 'badge-violet' : 'badge-blue'">{{ frameworkBadge(spec) }}</span>
            </div>
            <div class="small muted sc-frame-desc">{{ spec.description }}</div>
            <div class="sc-frame-meta">
              <span>PHP ≥ {{ spec.php_min }}</span>
              <span>需 Composer</span>
              <span v-if="spec.supports_database">可选建库</span>
              <span v-else-if="spec.default_port">独立端口 {{ spec.default_port }}</span>
            </div>
            <span v-if="form.framework === spec.id" class="sc-frame-check"><Icon name="check" :size="13" /></span>
          </button>
        </div>
        <div class="notice-bar" style="margin-top: 14px">
          <Icon name="info" :size="15" />
          <span>
            不确定选哪个？ThinkPHP 适合快速上手的中小型项目，Laravel 生态完善，Webman 是常驻内存的 CLI 项目（在「CLI 项目」中启动与停止）。
          </span>
        </div>
      </template>
      <div class="sc-actions">
        <span class="small muted">创建后可随时在站点 / CLI 项目页启动、切换 PHP 版本或编辑配置。</span>
        <span class="spacer" />
        <button class="btn btn-primary" type="button" :disabled="!form.framework" @click="goStep(2)">
          下一步 <Icon name="chevron-right" :size="13" />
        </button>
      </div>
    </section>

    <!-- Step 2：项目设置 -->
    <section v-else-if="scaffold.step === 2 && !scaffold.creating" class="card">
      <div class="card-title"><Icon name="edit" /> 项目设置</div>

      <div class="sc-form-grid">
        <div class="field">
          <label for="sc-name">项目名称</label>
          <input id="sc-name" v-model="form.name" type="text" maxlength="60" placeholder="例如 my-blog" autocomplete="off" @input="form.name = form.name" />
          <span v-if="nameError" class="hint sc-err">{{ nameError }}</span>
          <span v-else class="hint">用于站点名称与默认域名，最多 40 个字符。</span>
        </div>
        <div class="field">
          <label for="sc-slug">
            项目标识
            <span v-if="!form.slugTouched" class="badge badge-blue" style="margin-left: 6px">自动</span>
            <span v-else class="badge badge-amber" style="margin-left: 6px">自定义</span>
          </label>
          <div class="row" style="gap: 6px">
            <input
              id="sc-slug"
              v-model="form.slug"
              type="text"
              maxlength="64"
              placeholder="my-blog"
              autocomplete="off"
              @input="scaffold.markSlugTouched()"
            />
            <button v-if="form.slugTouched" class="btn btn-sm" type="button" @click="scaffold.resetAutoSlug()">自动生成</button>
          </div>
          <span v-if="slugError" class="hint sc-err">{{ slugError }}</span>
          <span v-else class="hint">同时用作站点 id 与 vhost 文件名：小写字母、数字、连字符。</span>
        </div>

        <div class="field sc-span-2">
          <label>项目位置</label>
          <div class="sc-path-preview mono" :title="targetPreview">{{ targetPreview }}</div>
          <span class="hint">默认创建在数据目录的 www 下；可在「更多选项」中修改存放目录。</span>
        </div>

        <template v-if="isWeb">
          <div class="field">
            <label>访问方式</label>
            <div class="seg" role="radiogroup" aria-label="访问方式">
              <button type="button" class="seg-btn" :class="{ active: form.addressMode === 'hosts' }" role="radio" :aria-checked="form.addressMode === 'hosts'" @click="form.addressMode = 'hosts'">域名</button>
              <button type="button" class="seg-btn" :class="{ active: form.addressMode === 'port' }" role="radio" :aria-checked="form.addressMode === 'port'" @click="form.addressMode = 'port'">端口</button>
            </div>
          </div>
          <div v-if="form.addressMode === 'hosts'" class="field">
            <label for="sc-host">
              域名
              <span v-if="!form.hostTouched" class="badge badge-blue" style="margin-left: 6px">自动</span>
            </label>
            <div class="row" style="gap: 6px">
              <input id="sc-host" v-model="form.host" type="text" placeholder="my-blog.test" autocomplete="off" @input="form.hostTouched = true" />
              <button v-if="form.hostTouched" class="btn btn-sm" type="button" @click="scaffold.resetAutoHost()">自动生成</button>
            </div>
            <span v-if="hostError" class="hint sc-err">{{ hostError }}</span>
            <span v-else class="hint">保存后自动同步到 hosts（<code>127.0.0.1 {{ hostPreview }}</code>）。</span>
          </div>
          <div v-else class="field">
            <label for="sc-port">端口</label>
            <input id="sc-port" v-model="form.listenPort" type="text" inputmode="numeric" maxlength="5" autocomplete="off" placeholder="自动分配（留空）" />
            <span v-if="portError" class="hint sc-err">{{ portError }}</span>
            <span v-else class="hint">留空时自动分配空闲端口；访问地址为 http://127.0.0.1:端口/。</span>
          </div>
        </template>
        <template v-else>
          <div class="field">
            <label for="sc-cli-port">服务端口</label>
            <input id="sc-cli-port" v-model="form.listenPort" type="text" inputmode="numeric" maxlength="5" autocomplete="off" placeholder="默认 8787" />
            <span v-if="portError" class="hint sc-err">{{ portError }}</span>
            <span v-else class="hint">留空使用默认 8787；修改后会写入项目配置文件（config/process.php）。</span>
          </div>
        </template>

        <div class="field">
          <label for="sc-php">
            运行环境 · PHP 版本
          </label>
          <div class="row" style="gap: 6px">
            <select id="sc-php" v-model="form.phpVersion">
              <option v-if="!installedPhp.includes(form.phpVersion)" :value="form.phpVersion" disabled>
                PHP {{ form.phpVersion || '—' }}（未安装）
              </option>
              <option v-for="v in installedPhp" :key="v" :value="v">{{ phpLabel(v) }}</option>
            </select>
            <button class="btn btn-sm" type="button" title="前往运行时" @click="goRuntimes"><Icon name="runtimes" :size="13" /></button>
          </div>
          <span v-if="phpError" class="hint sc-err">{{ phpError }}</span>
          <span v-else class="hint">
            {{ scaffold.selectedSpec?.name }} 要求 PHP ≥ {{ scaffold.selectedSpec?.php_min }}；需要其它版本请到运行时安装。
          </span>
        </div>
        <div class="field">
          <label for="sc-mirror">Composer 镜像源</label>
          <select id="sc-mirror" v-model="form.mirror" @change="scaffold.markMirrorTouched()">
            <option v-for="m in SCAFFOLD_MIRRORS" :key="m.id" :value="m.id">{{ m.label }}</option>
          </select>
          <span class="hint">{{ mirrorDesc }} · 仅本次创建生效，不改全局 Composer 配置。</span>
        </div>
      </div>

      <!-- 数据库 -->
      <div v-if="isWeb && supportsDb" class="sc-db-block">
        <div class="row">
          <label class="sc-switch">
            <input v-model="form.createDatabase" type="checkbox" />
            <span>创建数据库并写入 .env</span>
          </label>
          <span class="spacer" />
          <span v-if="form.createDatabase && installedDbs.size === 0" class="tiny sc-warn-text">
            未检测到已安装的 MySQL / MariaDB，请先在运行时安装，或关闭此项。
          </span>
        </div>
        <div v-if="form.createDatabase" class="sc-form-grid" style="margin-top: 10px">
          <div class="field">
            <label>数据库引擎</label>
            <div class="seg" role="radiogroup" aria-label="数据库引擎">
              <button type="button" class="seg-btn" :class="{ active: form.dbEngine === '' }" role="radio" :aria-checked="form.dbEngine === ''" @click="pickDb('')">自动</button>
              <button type="button" class="seg-btn" :class="{ active: form.dbEngine === 'mysql' }" role="radio" :aria-checked="form.dbEngine === 'mysql'" @click="pickDb('mysql')">
                MySQL<span v-if="!installedDbs.has('mysql')" class="tiny">（未安装）</span>
              </button>
              <button type="button" class="seg-btn" :class="{ active: form.dbEngine === 'mariadb' }" role="radio" :aria-checked="form.dbEngine === 'mariadb'" @click="pickDb('mariadb')">
                MariaDB<span v-if="!installedDbs.has('mariadb')" class="tiny">（未安装）</span>
              </button>
            </div>
            <span class="hint">自动：优先使用已安装的引擎（MySQL 优先）。</span>
          </div>
          <div class="field">
            <label for="sc-db">
              数据库名
              <span v-if="!form.dbNameTouched" class="badge badge-blue" style="margin-left: 6px">自动</span>
            </label>
            <div class="row" style="gap: 6px">
              <input id="sc-db" v-model="form.dbName" type="text" maxlength="64" placeholder="my_blog" autocomplete="off" @input="form.dbNameTouched = true" />
              <button v-if="form.dbNameTouched" class="btn btn-sm" type="button" @click="scaffold.resetAutoDbName()">自动生成</button>
            </div>
            <span class="hint">同名数据库已存在时直接复用，不会清空数据；使用本机 root 账号（密码见设置），写入项目 .env。</span>
          </div>
        </div>
      </div>

      <!-- 更多选项 -->
      <details class="sc-more">
        <summary>更多选项（存放位置、分组）</summary>
        <div class="sc-form-grid" style="margin-top: 10px">
          <div class="field">
            <label for="sc-parent">存放目录</label>
            <div class="row" style="gap: 6px">
              <input id="sc-parent" v-model="form.parentDir" type="text" placeholder="默认数据目录\\www" autocomplete="off" />
              <button class="btn btn-sm" type="button" @click="scaffold.restoreDefaultParent()">恢复默认</button>
            </div>
            <span class="hint">绝对路径，仅支持英文、数字且不含空格；项目将创建在该目录下的「项目标识」文件夹。</span>
          </div>
          <div v-if="isWeb" class="field">
            <label for="sc-group">站点分组（可选）</label>
            <input id="sc-group" v-model="form.group" type="text" maxlength="30" placeholder="例如 学习 / 公司项目" autocomplete="off" />
            <span class="hint">用于在「站点」页按分组筛选，留空为未分组。</span>
          </div>
        </div>
      </details>

      <div class="sc-summary-bar">
        <span class="small muted">
          将要创建：{{ scaffold.selectedSpec?.name }} ·
          {{ isWeb ? (form.addressMode === 'hosts' ? hostPreview : `端口 ${form.listenPort || '自动'}`) : `端口 ${form.listenPort || '8787'}` }}
          · PHP {{ form.phpVersion }}
          <template v-if="isWeb && supportsDb && form.createDatabase"> · 数据库 {{ form.dbName || form.slug.replace(/-/g, '_') }}</template>
          <template v-else-if="isWeb && supportsDb"> · 不创建数据库</template>
        </span>
        <span class="spacer" />
        <button class="btn" type="button" @click="prevStep">上一步</button>
        <button class="btn btn-primary" type="button" :disabled="!!step2Error" :title="step2Error" @click="goStep(3)">
          下一步：预检 <Icon name="chevron-right" :size="13" />
        </button>
      </div>
    </section>

    <!-- 预检 -->
    <section v-else-if="scaffold.step === 3 && (scaffold.phase === 'ready' || scaffold.phase === 'preflighting')" class="card">
      <div class="card-title">
        <Icon name="check" /> 预检
        <span class="spacer" />
        <button class="btn btn-sm" type="button" :disabled="scaffold.phase === 'preflighting'" @click="runPreflightNow">
          <span v-if="scaffold.phase === 'preflighting'" class="spin" /><Icon v-else name="refresh" :size="13" /> 重新预检
        </button>
      </div>

      <div v-if="scaffold.phase === 'preflighting'" class="sc-loading">
        <span class="spin" /> 正在检查运行环境与目标位置…
      </div>
      <div v-else-if="scaffold.preflightError" class="alert alert-error">
        <Icon name="warning" :size="16" />
        <div style="flex: 1">预检失败：{{ scaffold.preflightError }}</div>
        <button class="btn btn-sm" type="button" @click="runPreflightNow">重试</button>
      </div>
      <template v-else-if="scaffold.preflight">
        <div class="alert" :class="resultBanner.cls" role="status">
          <Icon :name="errors.length ? 'warning' : warnings.length ? 'info' : 'check'" :size="16" />
          <div style="flex: 1">{{ resultBanner.text }}<span v-if="scaffold.preflightStale" class="sc-stale"> · 设置已变更，正在重新检查…</span></div>
        </div>

        <!-- 需要处理 -->
        <div v-if="errors.length" class="sc-issue-group">
          <div class="sc-group-title">需要处理（{{ errors.length }}）</div>
          <div v-for="(it, idx) in errors" :key="`${it.code}-${idx}`" class="sc-issue sc-issue-error">
            <span class="sc-issue-dot" aria-hidden="true">!</span>
            <div class="sc-issue-body">
              <div class="small">{{ it.message }}</div>
            </div>
            <button
              v-if="it.fix"
              class="btn btn-sm btn-primary"
              type="button"
              :disabled="!!fixing"
              @click="doFix(it, idx)"
            >
              <span v-if="fixing === fixKey(it, idx)" class="spin" />
              {{ fixing === fixKey(it, idx) ? '处理中…' : fixLabel(it) }}
            </button>
          </div>
        </div>

        <!-- 提示 -->
        <div v-if="warnings.length" class="sc-issue-group">
          <div class="sc-group-title">提示（{{ warnings.length }}）</div>
          <div v-for="(it, idx) in warnings" :key="`w-${it.code}-${idx}`" class="sc-issue sc-issue-warn">
            <span class="sc-issue-dot" aria-hidden="true">i</span>
            <div class="sc-issue-body">
              <div class="small">{{ it.message }}</div>
            </div>
            <button
              v-if="it.fix"
              class="btn btn-sm"
              type="button"
              :disabled="!!fixing"
              @click="doFix(it, idx)"
            >
              <span v-if="fixing === fixKey(it, idx)" class="spin" />
              {{ fixLabel(it) }}
            </button>
          </div>
        </div>

        <!-- 检查通过（折叠） -->
        <details v-if="passedChecks.length" class="sc-passed">
          <summary>{{ passedChecks.length }} 项检查通过</summary>
          <ul class="sc-passed-list">
            <li v-for="c in passedChecks" :key="c.id">
              <Icon name="check" :size="12" /> {{ c.label }}
            </li>
          </ul>
        </details>

        <!-- 将要创建摘要 -->
        <div class="sc-plan-card">
          <div class="sc-plan-title">将要创建</div>
          <dl class="sc-plan-grid">
              <dt>框架</dt>
              <dd>{{ scaffold.selectedSpec?.name }}<span v-if="!isWeb" class="badge badge-violet" style="margin-left: 6px">CLI 项目</span></dd>
              <dt>项目名称</dt>
              <dd>{{ scaffold.preflight.normalized.name }} <span class="mono muted">（{{ scaffold.preflight.normalized.site_id }}）</span></dd>
              <dt>{{ isWeb && scaffold.preflight.normalized.address_mode === 'port' ? '端口访问' : '访问地址' }}</dt>
              <dd class="mono">
                {{ isWeb ? (scaffold.preflight.normalized.address_mode === 'hosts' ? `http://${scaffold.preflight.normalized.host}/` : `http://127.0.0.1:${scaffold.preflight.normalized.listen_port}/`) : `http://127.0.0.1:${scaffold.preflight.normalized.listen_port}/` }}
              </dd>
              <dt>项目目录</dt>
              <dd class="mono break">{{ scaffold.preflight.normalized.root }}</dd>
              <template v-if="isWeb"><dt>站点根目录</dt><dd class="mono break">{{ scaffold.preflight.normalized.site_root }}</dd></template>
              <dt>PHP 版本</dt>
              <dd>PHP {{ scaffold.preflight.normalized.php_version }}</dd>
              <template v-if="isWeb && supportsDb">
                <dt>数据库</dt>
                <dd v-if="scaffold.preflight.normalized.create_database">
                  {{ scaffold.preflight.normalized.db_engine === 'mariadb' ? 'MariaDB' : 'MySQL' }} · <span class="mono">{{ scaffold.preflight.normalized.db_name }}</span>
                </dd>
                <dd v-else class="muted">不创建数据库</dd>
              </template>
              <dt>Composer 镜像源</dt>
              <dd>{{ SCAFFOLD_MIRRORS.find((m) => m.id === scaffold.preflight?.normalized.mirror)?.label ?? scaffold.preflight.normalized.mirror }}</dd>
          </dl>
        </div>

        <div class="sc-actions">
          <button class="btn" type="button" @click="scaffold.backToEdit()">
            <Icon name="chevron-left" :size="13" /> 返回修改
          </button>
          <span class="spacer" />
          <button class="btn btn-primary" type="button" :disabled="!scaffold.preflight.ok || scaffold.preflightStale" @click="startCreate">
            <Icon name="play" :size="13" /> 开始创建
          </button>
        </div>
      </template>
    </section>

    <!-- 执行中 -->
    <section v-else-if="scaffold.phase === 'creating'" class="card">
      <div class="card-title">
        <span class="spin" /> 正在创建 {{ scaffold.selectedSpec?.name || scaffold.report?.framework_name || '' }} 项目
        <span class="spacer" />
        <span class="small muted mono">{{ elapsedText }}</span>
      </div>
      <div class="sc-progress-head">
        <div class="small">{{ scaffold.progressMessage || '正在准备…' }}</div>
        <div v-if="scaffold.progressPercent != null" class="small muted">{{ scaffold.progressPercent }}%</div>
      </div>
      <div class="progress" :class="{ indeterminate: scaffold.progressPercent == null }" role="progressbar" :aria-valuenow="scaffold.progressPercent ?? undefined" aria-valuemin="0" aria-valuemax="100">
        <span v-if="scaffold.progressPercent != null" :style="{ width: `${scaffold.progressPercent}%` }" />
      </div>

      <ol class="sc-timeline" aria-label="创建阶段">
        <li v-for="(p, idx) in timelinePhases" :key="p.id" class="sc-tl-item" :class="phaseStatus(p.id)">
          <span class="sc-tl-dot" aria-hidden="true">
            <Icon v-if="phaseStatus(p.id) === 'done'" name="check" :size="11" />
            <span v-else-if="phaseStatus(p.id) === 'active'" class="spin" />
            <Icon v-else-if="phaseStatus(p.id) === 'failed'" name="close" :size="11" />
            <template v-else>{{ idx + 1 }}</template>
          </span>
          <span class="sc-tl-label">{{ p.label }}</span>
          <span v-if="phaseStatus(p.id) === 'active' && idx === 0" class="tiny muted">进行中</span>
        </li>
      </ol>

      <div v-if="scaffold.attempts.length" class="sc-attempt-inline">
        <span class="tiny muted">镜像尝试：</span>
        <span v-for="a in scaffold.attempts" :key="a.mirror" class="badge" :class="a.ok ? 'badge-green' : 'badge-amber'">
          {{ a.name }}{{ a.ok ? ' 成功' : ' 失败' }}
        </span>
      </div>

      <div class="sc-console-head">
        <span class="small muted">构建输出</span>
        <span class="spacer" />
        <button v-if="!followLog" class="btn btn-sm" type="button" @click="jumpToLatest">跳到最新</button>
        <button class="btn btn-sm" type="button" @click="copyText(logText, '日志已复制')">复制日志</button>
      </div>
      <div
        ref="consoleEl"
        class="sc-console sc-console-lines"
        role="log"
        aria-live="polite"
        @scroll="onConsoleScroll"
      >
        <template v-if="scaffold.logs.length">
          <div v-for="(l, i) in scaffold.logs" :key="i" class="sc-log-line">
            <span class="sc-log-tag" :class="`tag-${l.tag}`" :data-tag="l.tag">{{ SCAFFOLD_LOG_TAG_LABELS[l.tag] || 'INFO' }}</span>
            <span class="sc-log-text">{{ l.text }}</span>
          </div>
        </template>
        <span v-else class="sc-log-empty">（等待输出…）</span>
      </div>

      <div class="sc-actions">
        <span class="small muted">
          {{ scaffold.cancelling ? '正在取消，等待当前步骤安全停止…' : canCancel ? '允许离开本页，任务会继续并在右下角显示进度。' : '项目正在移动到位或登记站点，此阶段不可取消。' }}
        </span>
        <span class="spacer" />
        <button class="btn btn-danger" type="button" :disabled="!canCancel || scaffold.cancelling" :title="canCancel ? '' : '移动/登记阶段不可取消'" @click="cancelCreate">
          <span v-if="scaffold.cancelling" class="spin" /> {{ scaffold.cancelling ? '正在取消…' : '取消创建' }}
        </button>
      </div>
    </section>

    <!-- 结果 -->
    <template v-else-if="['succeeded', 'partial', 'failed', 'cancelled'].includes(scaffold.phase)">
      <section class="card sc-result" :class="`sc-result-${resultKind}`">
        <div class="sc-result-head">
          <span class="sc-result-icon">
            <Icon :name="resultKind === 'succeeded' ? 'check' : resultKind === 'failed' ? 'warning' : resultKind === 'cancelled' ? 'close' : 'info'" :size="20" />
          </span>
          <div style="flex: 1">
            <div class="sc-result-title">
              <template v-if="resultKind === 'succeeded'">{{ scaffold.report?.framework_name }} 项目已创建</template>
              <template v-else-if="resultKind === 'partial'">项目已创建，但站点登记失败</template>
              <template v-else-if="resultKind === 'failed'">创建失败{{ failedPhaseLabel ? `：${failedPhaseLabel}` : '' }}</template>
              <template v-else>已取消创建</template>
            </div>
            <div class="small muted sc-result-msg">{{ scaffold.report?.message || scaffold.failureMessage }}</div>
          </div>
          <span v-if="scaffold.report?.ok" class="badge badge-green">成功</span>
          <span v-else-if="resultKind === 'partial'" class="badge badge-amber">部分成功</span>
          <span v-else-if="resultKind === 'failed'" class="badge badge-red">失败</span>
          <span v-else class="badge">已取消</span>
        </div>

        <!-- 成功 / 部分成功信息 -->
        <template v-if="resultKind === 'succeeded' || resultKind === 'partial'">
          <dl class="sc-plan-grid sc-result-grid">
            <template v-if="scaffold.report?.site">
              <dt>项目名称</dt>
              <dd>{{ scaffold.report.site.name }} <span class="mono muted">（{{ scaffold.report.site.id }}）</span></dd>
              <dt>访问地址</dt>
              <dd>
                <a v-if="scaffold.report.url" class="mono sc-url" href="#" @click.prevent="openSite(scaffold.report.url)">{{ scaffold.report.url }}</a>
                <span v-else class="muted">—</span>
              </dd>
              <dt>项目目录</dt>
              <dd class="mono break">{{ scaffold.report.root }}</dd>
              <dt>PHP 版本</dt>
              <dd>PHP {{ scaffold.report.site.php_version }}</dd>
              <template v-if="!scaffold.report.is_cli"><dt>伪静态</dt><dd>{{ scaffold.report.site.rewrite_preset || '无' }}</dd></template>
            </template>
            <template v-else>
              <dt>项目目录</dt>
              <dd class="mono break">{{ scaffold.report?.root }}</dd>
            </template>
            <template v-if="scaffold.report?.database">
              <dt>数据库</dt>
              <dd>
                {{ scaffold.report.database.engine === 'mariadb' ? 'MariaDB' : 'MySQL' }} · <span class="mono">{{ scaffold.report.database.name }}</span>
                <span class="badge" :class="scaffold.report.database.created ? 'badge-green' : 'badge-blue'" style="margin-left: 6px">
                  {{ scaffold.report.database.created ? '已创建' : '已存在（复用）' }}
                </span>
                <span v-if="scaffold.report.database.migrated" class="badge badge-green" style="margin-left: 4px">已迁移</span>
              </dd>
            </template>
          </dl>
        </template>

        <!-- 失败/取消信息 -->
        <template v-if="resultKind === 'failed'">
          <div v-if="scaffold.report?.attempts?.length" class="sc-attempt-list">
            <div class="small sc-group-title" style="margin-bottom: 6px">镜像源尝试结果</div>
            <div v-for="a in scaffold.report.attempts" :key="a.mirror" class="row small" style="gap: 8px; margin-bottom: 4px">
              <span class="badge" :class="a.ok ? 'badge-green' : 'badge-red'">{{ a.ok ? '成功' : '失败' }}</span>
              <strong>{{ a.name }}</strong>
              <span class="muted">{{ a.message }}</span>
            </div>
          </div>
          <div v-if="scaffold.report?.attempts?.length" class="sc-retry-row">
            <label class="small muted" for="sc-retry-mirror">换一个镜像重试：</label>
            <select id="sc-retry-mirror" v-model="retryMirror">
              <option v-for="m in SCAFFOLD_MIRRORS" :key="m.id" :value="m.id">{{ m.label }}</option>
            </select>
            <button class="btn btn-sm btn-primary" type="button" @click="retryWithMirror">
              <Icon name="refresh" :size="13" /> 用所选镜像重试
            </button>
          </div>
        </template>

        <div v-if="resultWarnings.length" class="sc-result-warnings">
          <div v-for="(w, i) in resultWarnings" :key="i" class="small sc-warn-line">
            <Icon name="info" :size="13" /> {{ w }}
          </div>
        </div>

        <!-- 日志 -->
        <details v-if="(resultKind === 'failed' || resultKind === 'partial') && logText" class="sc-result-log" open>
          <summary>日志（尾部）</summary>
          <pre class="sc-console">{{ logText }}</pre>
          <div class="row" style="margin-top: 8px">
            <button class="btn btn-sm" type="button" @click="copyText(errorCopyText, '错误信息已复制')">复制错误信息</button>
          </div>
        </details>

        <!-- 阶段结果（失败时便于定位） -->
        <details v-if="(scaffold.report?.phases?.length ?? 0) > 0" class="sc-result-log" :open="resultKind === 'failed'">
          <summary>阶段记录（{{ scaffold.report?.phases?.length }}）</summary>
          <ul class="sc-phase-list">
            <li v-for="ph in scaffold.report?.phases" :key="ph.phase" class="row" style="gap: 8px; padding: 3px 0">
              <Icon :name="ph.ok ? 'check' : 'close'" :size="13" />
              <strong class="small">{{ SCAFFOLD_PHASE_LABELS[ph.phase] ?? ph.phase }}</strong>
              <span class="small muted">{{ ph.message }}</span>
              <span class="spacer" />
              <span class="tiny muted mono">{{ (ph.duration_ms / 1000).toFixed(1) }}s</span>
            </li>
          </ul>
        </details>

        <!-- 操作 -->
        <div class="sc-actions">
          <template v-if="resultKind === 'succeeded'">
            <template v-if="scaffold.report?.is_cli">
              <button v-if="cliStatus !== 'running'" class="btn btn-primary" type="button" :disabled="cliStarting" @click="startCliProject">
                <span v-if="cliStarting" class="spin" /><Icon v-else name="play" :size="13" /> 启动项目
              </button>
              <button v-else class="btn btn-primary" type="button" @click="openSite(scaffold.report?.url)">
                <Icon name="external" :size="13" /> 打开地址
              </button>
              <button class="btn" type="button" @click="goProjects"><Icon name="projects" :size="13" /> 去 CLI 项目</button>
            </template>
            <template v-else>
              <button class="btn btn-primary" type="button" @click="openSite(scaffold.report?.url)">
                <Icon name="external" :size="13" /> 打开站点
              </button>
              <button class="btn" type="button" @click="goSiteDetail"><Icon name="edit" :size="13" /> 查看站点详情</button>
            </template>
            <button class="btn" type="button" @click="revealProject()"><Icon name="folder" :size="13" /> 打开项目目录</button>
            <span class="spacer" />
            <button class="btn" type="button" @click="copyText(scaffold.report?.root || '', '路径已复制')">复制路径</button>
            <button class="btn" type="button" @click="again"><Icon name="plus" :size="13" /> 再创建一个</button>
          </template>
          <template v-else-if="resultKind === 'partial'">
            <button class="btn btn-primary" type="button" @click="revealProject()"><Icon name="folder" :size="13" /> 打开项目目录</button>
            <button v-if="scaffold.report?.is_cli" class="btn" type="button" @click="goProjects"><Icon name="projects" :size="13" /> 去「CLI 项目」手工导入</button>
            <button v-else class="btn" type="button" @click="goNewSite"><Icon name="plus" :size="13" /> 去「新建站点」手工登记</button>
            <span class="spacer" />
            <button class="btn" type="button" @click="copyText(scaffold.report?.root || '', '路径已复制')">复制路径</button>
            <button class="btn" type="button" @click="again"><Icon name="plus" :size="13" /> 再创建一个</button>
          </template>
          <template v-else-if="resultKind === 'failed'">
            <button class="btn" type="button" @click="scaffold.backToEdit()"><Icon name="chevron-left" :size="13" /> 返回修改</button>
            <button class="btn btn-primary" type="button" @click="retryCurrent"><Icon name="refresh" :size="13" /> 重试</button>
            <span class="spacer" />
            <button v-if="scaffold.report?.root_exists" class="btn" type="button" @click="revealProject()"><Icon name="folder" :size="13" /> 打开目录</button>
            <button class="btn" type="button" @click="copyText(errorCopyText, '错误信息已复制')">复制错误信息</button>
            <button class="btn" type="button" @click="again"><Icon name="plus" :size="13" /> 重新开始</button>
          </template>
          <template v-else>
            <span class="small muted">未创建站点/项目，临时目录已清理。</span>
            <span class="spacer" />
            <button class="btn" type="button" @click="scaffold.backToEdit()"><Icon name="chevron-left" :size="13" /> 返回修改</button>
            <button class="btn btn-primary" type="button" @click="again"><Icon name="plus" :size="13" /> 重新开始</button>
          </template>
        </div>
      </section>
    </template>
  </div>
</template>

<style scoped>
.sc-page {
  max-width: 1080px;
}

/* 步骤条 */
.sc-steps {
  display: flex;
  align-items: center;
  gap: 6px;
  list-style: none;
  margin: 0 0 14px;
  padding: 0;
}
.sc-step {
  display: flex;
  align-items: center;
  gap: 6px;
  flex: 1;
  min-width: 0;
}
.sc-step-btn {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--text-2);
  padding: 6px 8px;
  border-radius: var(--radius-sm);
  font-size: 13px;
  cursor: pointer;
  white-space: nowrap;
}
.sc-step-btn:disabled {
  cursor: default;
  opacity: 0.75;
}
.sc-step.active .sc-step-btn {
  color: var(--text);
  font-weight: 600;
  background: var(--primary-soft);
}
.sc-step.done .sc-step-btn {
  color: var(--text-2);
}
.sc-step-num {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 22px;
  height: 22px;
  border-radius: 50%;
  border: 1px solid var(--border-strong);
  font-size: 12px;
  background: var(--panel);
  color: var(--text-2);
  flex: none;
}
.sc-step.active .sc-step-num {
  border-color: var(--primary);
  background: var(--primary);
  color: #fff;
}
.sc-step.done .sc-step-num {
  border-color: var(--success);
  background: var(--success);
  color: #fff;
}
.sc-step-line {
  flex: 1;
  height: 1px;
  background: var(--border);
  min-width: 12px;
}

/* 框架卡片 */
.sc-card-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(220px, 1fr));
  gap: 12px;
}
.sc-frame-card {
  position: relative;
  display: flex;
  flex-direction: column;
  gap: 8px;
  text-align: left;
  padding: 14px;
  border-radius: var(--radius);
  border: 1px solid var(--border);
  background: var(--panel);
  color: var(--text);
  cursor: pointer;
  transition: border-color 0.15s, box-shadow 0.15s, transform 0.15s;
  font: inherit;
}
.sc-frame-card:hover {
  border-color: var(--border-strong);
  box-shadow: var(--shadow);
  transform: translateY(-1px);
}
.sc-frame-card:focus-visible {
  outline: 2px solid var(--primary);
  outline-offset: 2px;
}
.sc-frame-card.selected {
  border-color: var(--primary);
  box-shadow: 0 0 0 1px var(--primary), var(--shadow);
}
.sc-frame-head {
  display: flex;
  align-items: center;
  gap: 8px;
}
.sc-frame-desc {
  min-height: 34px;
  line-height: 1.5;
}
.sc-frame-meta {
  display: flex;
  flex-wrap: wrap;
  gap: 4px 10px;
  font-size: 12px;
  color: var(--text-3);
}
.sc-frame-check {
  position: absolute;
  top: 10px;
  right: 10px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 20px;
  height: 20px;
  border-radius: 50%;
  background: var(--primary);
  color: #fff;
}
.sc-skeleton {
  height: 132px;
  background: linear-gradient(90deg, var(--panel-2) 25%, var(--border) 37%, var(--panel-2) 63%);
  background-size: 400% 100%;
  animation: sc-shimmer 1.4s ease infinite;
  cursor: default;
}
@keyframes sc-shimmer {
  0% { background-position: 100% 0; }
  100% { background-position: 0 0; }
}

/* 表单 */
.sc-form-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 12px 16px;
}
.sc-span-2 {
  grid-column: 1 / -1;
}
.sc-err {
  color: var(--danger);
}
.sc-path-preview {
  padding: 8px 10px;
  border-radius: var(--radius-sm);
  border: 1px dashed var(--border-strong);
  background: var(--panel-2);
  font-size: 13px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.sc-db-block {
  margin-top: 14px;
  padding: 12px 14px;
  border-radius: var(--radius);
  border: 1px solid var(--border);
  background: var(--panel-2);
}
.sc-switch {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  font-size: 13px;
  cursor: pointer;
}
.sc-warn-text {
  color: var(--warn);
}
.sc-more {
  margin-top: 14px;
  border-top: 1px dashed var(--border);
  padding-top: 10px;
}
.sc-more > summary {
  cursor: pointer;
  font-size: 13px;
  color: var(--text-2);
  user-select: none;
}
.sc-summary-bar,
.sc-actions {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
  margin-top: 16px;
}
.sc-actions .spacer,
.sc-summary-bar .spacer {
  flex: 1;
}

/* 预检 */
.sc-loading {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 18px 4px;
  color: var(--text-2);
  font-size: 13px;
}
.sc-issue-group {
  margin: 10px 0;
}
.sc-group-title {
  font-size: 12px;
  color: var(--text-2);
  margin-bottom: 6px;
  font-weight: 600;
}
.sc-issue {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 9px 11px;
  border-radius: var(--radius-sm);
  border: 1px solid var(--border);
  margin-bottom: 6px;
  background: var(--panel);
}
.sc-issue-error {
  border-color: color-mix(in srgb, var(--danger) 35%, var(--border));
  background: var(--danger-soft);
}
.sc-issue-warn {
  border-color: color-mix(in srgb, var(--warn) 35%, var(--border));
  background: var(--warn-soft);
}
.sc-issue-dot {
  flex: none;
  width: 20px;
  height: 20px;
  border-radius: 50%;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  font-size: 12px;
  font-weight: 700;
  color: #fff;
}
.sc-issue-error .sc-issue-dot {
  background: var(--danger);
}
.sc-issue-warn .sc-issue-dot {
  background: var(--warn);
}
.sc-issue-body {
  flex: 1;
  min-width: 0;
  word-break: break-word;
}
.sc-passed {
  margin: 10px 0;
  font-size: 12px;
  color: var(--text-2);
}
.sc-passed > summary {
  cursor: pointer;
  user-select: none;
}
.sc-passed-list {
  list-style: none;
  margin: 8px 0 0;
  padding: 0;
  display: flex;
  flex-wrap: wrap;
  gap: 6px 14px;
}
.sc-passed-list li {
  display: inline-flex;
  align-items: center;
  gap: 4px;
}
.sc-stale {
  color: var(--warn);
}
.sc-plan-card {
  margin-top: 14px;
  padding: 12px 14px;
  border-radius: var(--radius);
  border: 1px solid var(--border);
  background: var(--panel-2);
}
.sc-plan-title {
  font-size: 12px;
  font-weight: 600;
  color: var(--text-2);
  margin-bottom: 8px;
}
.sc-plan-grid {
  display: grid;
  grid-template-columns: 88px minmax(0, 1fr);
  gap: 6px 12px;
  margin: 0;
  font-size: 13px;
}
.sc-plan-grid dt {
  color: var(--text-2);
}
.sc-plan-grid dd {
  margin: 0;
  min-width: 0;
  word-break: break-word;
}
.sc-plan-grid dd.break {
  word-break: break-all;
}
.sc-url {
  color: var(--primary);
  text-decoration: none;
}
.sc-url:hover {
  text-decoration: underline;
}

/* 执行态 */
.sc-progress-head {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 12px;
  margin-bottom: 6px;
}
.sc-timeline {
  list-style: none;
  margin: 16px 0 8px;
  padding: 0;
  display: grid;
  gap: 2px;
}
.sc-tl-item {
  display: flex;
  align-items: center;
  gap: 9px;
  padding: 6px 2px;
  color: var(--text-3);
  font-size: 13px;
}
.sc-tl-dot {
  width: 20px;
  height: 20px;
  border-radius: 50%;
  border: 1px solid var(--border-strong);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  font-size: 11px;
  flex: none;
  background: var(--panel);
}
.sc-tl-item.done {
  color: var(--text-2);
}
.sc-tl-item.done .sc-tl-dot {
  border-color: var(--success);
  background: var(--success);
  color: #fff;
}
.sc-tl-item.active {
  color: var(--text);
  font-weight: 600;
}
.sc-tl-item.active .sc-tl-dot {
  border-color: var(--primary);
  color: var(--primary);
}
.sc-tl-item.failed {
  color: var(--danger);
  font-weight: 600;
}
.sc-tl-item.failed .sc-tl-dot {
  border-color: var(--danger);
  background: var(--danger);
  color: #fff;
}
.sc-attempt-inline {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
  margin: 8px 0;
}
.sc-console-head {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-top: 12px;
}
.sc-console {
  margin: 6px 0 0;
  padding: 10px 12px;
  min-height: 88px;
  max-height: 220px;
  overflow: auto;
  border-radius: var(--radius-sm);
  border: 1px solid var(--border);
  background: var(--panel-2);
  color: var(--text-2);
  font-family: var(--mono);
  font-size: 12px;
  line-height: 1.55;
  white-space: pre-wrap;
  word-break: break-word;
}

/* 结构化构建输出（创建中）：每行 = 语义标签徽标 + 原文，不再把 stderr 一律标成错误 */
.sc-console-lines {
  display: block;
  white-space: normal;
}
.sc-log-line {
  display: flex;
  align-items: flex-start;
  gap: 8px;
  line-height: 1.55;
  white-space: pre-wrap;
  word-break: break-word;
}
.sc-log-line + .sc-log-line {
  margin-top: 2px;
}
.sc-log-tag {
  flex: none;
  display: inline-block;
  min-width: 34px;
  padding: 0 6px;
  border: 1px solid transparent;
  border-radius: 4px;
  font-size: 11px;
  font-weight: 600;
  line-height: 18px;
  letter-spacing: 0.02em;
  text-align: center;
  white-space: nowrap;
  background: var(--panel);
  color: var(--text-2);
}
.sc-log-tag.tag-info {
  background: color-mix(in srgb, var(--text-2) 10%, transparent);
  color: var(--text-2);
}
.sc-log-tag.tag-notice {
  background: rgba(100, 116, 139, 0.13);
  color: #475569;
}
.sc-log-tag.tag-progress {
  background: var(--primary-soft);
  color: var(--primary);
}
.sc-log-tag.tag-download {
  background: rgba(8, 145, 178, 0.12);
  color: #0e7490;
}
.sc-log-tag.tag-install,
.sc-log-tag.tag-config {
  background: var(--violet-soft);
  color: var(--violet);
}
.sc-log-tag.tag-success {
  background: var(--success-soft);
  color: var(--success);
}
.sc-log-tag.tag-warn {
  background: var(--warn-soft);
  color: var(--warn);
}
.sc-log-tag.tag-error {
  background: var(--danger-soft);
  color: var(--danger);
}
.sc-log-tag.tag-fail {
  background: #b91c1c;
  color: #fff;
  font-weight: 700;
}
html[data-theme='dark'] .sc-log-tag.tag-notice {
  background: rgba(148, 163, 184, 0.16);
  color: #a9b4c4;
}
html[data-theme='dark'] .sc-log-tag.tag-download {
  background: rgba(34, 211, 238, 0.14);
  color: #67e8f9;
}
html[data-theme='dark'] .sc-log-tag.tag-fail {
  background: #7f1d1d;
  color: #fecaca;
}
.sc-log-text {
  flex: 1;
  min-width: 0;
  white-space: pre-wrap;
  word-break: break-word;
  overflow-wrap: anywhere;
}
.sc-log-empty {
  color: var(--text-3);
}

/* 结果 */
.sc-result-head {
  display: flex;
  align-items: flex-start;
  gap: 12px;
}
.sc-result-icon {
  width: 38px;
  height: 38px;
  border-radius: 50%;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex: none;
}
.sc-result-succeeded .sc-result-icon {
  background: var(--success-soft);
  color: var(--success);
}
.sc-result-partial .sc-result-icon,
.sc-result-cancelled .sc-result-icon {
  background: var(--warn-soft);
  color: var(--warn);
}
.sc-result-failed .sc-result-icon {
  background: var(--danger-soft);
  color: var(--danger);
}
.sc-result-title {
  font-size: 16px;
  font-weight: 600;
  color: var(--text);
  margin-bottom: 3px;
}
.sc-result-msg {
  line-height: 1.5;
  word-break: break-word;
}
.sc-result-grid {
  margin-top: 14px;
  padding: 12px 14px;
  border-radius: var(--radius);
  border: 1px solid var(--border);
  background: var(--panel-2);
}
.sc-result-warnings {
  margin-top: 10px;
  display: grid;
  gap: 4px;
}
.sc-warn-line {
  display: flex;
  align-items: flex-start;
  gap: 6px;
  color: var(--warn);
}
.sc-attempt-list {
  margin-top: 12px;
  padding: 10px 12px;
  border-radius: var(--radius-sm);
  border: 1px solid var(--border);
  background: var(--panel-2);
}
.sc-retry-row {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
  margin-top: 8px;
}
.sc-result-log {
  margin-top: 12px;
  font-size: 12px;
}
.sc-result-log > summary {
  cursor: pointer;
  color: var(--text-2);
  user-select: none;
  margin-bottom: 4px;
}
.sc-phase-list {
  list-style: none;
  margin: 6px 0 0;
  padding: 0;
}

@media (max-width: 820px) {
  .sc-card-grid,
  .sc-form-grid {
    grid-template-columns: 1fr;
  }
  .sc-step-btn {
    font-size: 12px;
    padding: 4px;
  }
  .sc-plan-grid {
    grid-template-columns: 72px minmax(0, 1fr);
  }
}
@media (prefers-reduced-motion: reduce) {
  .sc-frame-card {
    transition: none;
  }
  .sc-skeleton {
    animation: none;
  }
}
</style>
