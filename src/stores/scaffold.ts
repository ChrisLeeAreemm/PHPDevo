// B6 创建框架项目：向导表单、预检、任务状态与事件（跨页面保留进度/结果）。
import { computed, reactive, ref } from 'vue';
import { defineStore } from 'pinia';
import { api } from '../api/ipc';
import {
  errText,
  scaffoldSlugify,
  type AddressMode,
  type FrameworkSpec,
  type ScaffoldLogLine,
  type ScaffoldMirrorAttempt,
  type ScaffoldOutput,
  type ScaffoldPreflight,
  type ScaffoldProgress,
  type ScaffoldReport,
  type ScaffoldRequest,
  type ScaffoldTaskSnapshot,
} from '../types/models';
import {
  classifyPlainLogLine,
  plainTextToLogLines,
} from '../utils/scaffoldLog';
import { useAppStore } from './app';
import { useSitesStore } from './sites';
import { useRuntimesStore } from './runtimes';

export type ScaffoldPhase =
  | 'idle'
  | 'preflighting'
  | 'ready'
  | 'creating'
  | 'succeeded'
  | 'partial'
  | 'failed'
  | 'cancelled';

export interface ScaffoldForm {
  framework: string;
  name: string;
  slug: string;
  slugTouched: boolean;
  parentDir: string;
  addressMode: AddressMode;
  host: string;
  hostTouched: boolean;
  listenPort: string;
  phpVersion: string;
  group: string;
  createDatabase: boolean;
  dbEngine: '' | 'mysql' | 'mariadb';
  dbName: string;
  dbNameTouched: boolean;
  mirror: string;
}

export const useScaffoldStore = defineStore('scaffold', () => {
  const catalog = ref<FrameworkSpec[]>([]);
  const catalogLoading = ref(false);
  const catalogError = ref('');
  const step = ref<1 | 2 | 3>(1);
  const phase = ref<ScaffoldPhase>('idle');
  const form = reactive<ScaffoldForm>({
    framework: '',
    name: '',
    slug: '',
    slugTouched: false,
    parentDir: '',
    addressMode: 'hosts',
    host: '',
    hostTouched: false,
    listenPort: '',
    phpVersion: '',
    group: '',
    createDatabase: true,
    dbEngine: '',
    dbName: '',
    dbNameTouched: false,
    mirror: '',
  });
  const preflight = ref<ScaffoldPreflight | null>(null);
  const preflightError = ref('');
  const preflightStale = ref(false);
  const taskId = ref('');
  const progressPhase = ref('prepare');
  const progressPercent = ref<number | null>(null);
  const progressMessage = ref('');
  const logs = ref<ScaffoldLogLine[]>([]);
  const startedAt = ref(0);
  const elapsed = ref(0);
  const report = ref<ScaffoldReport | null>(null);
  /** 当前任务快照里的请求回显（刷新/重载后恢复任务时用于回退展示数据库阶段等） */
  const taskRequest = ref<ScaffoldTaskSnapshot['request'] | null>(null);
  const failureMessage = ref('');
  const attempts = ref<ScaffoldMirrorAttempt[]>([]);
  const cancelling = ref(false);

  let timer: number | null = null;
  let preflightSeq = 0;
  /** 本页面发起的 create() 是否仍在进行（用于区分事件驱动的终态收敛） */
  let localCreate = false;
  let converging = false;
  let dbAutoDisabled = false;
  /** 用户是否在向导里手动改过镜像源（未改过时始终跟随设置中的 composer_mirror） */
  let mirrorTouched = false;
  /** 「再创建一个 / 重新开始」时已消费的任务号：restoreTask 不再用它的旧快照重放终态 */
  let ignoredTaskId = '';

  const selectedSpec = computed<FrameworkSpec | null>(
    () => catalog.value.find((f) => f.id === form.framework) ?? null,
  );
  const creating = computed(() => phase.value === 'creating');
  const busy = computed(() => phase.value === 'creating');
  const defaultParentDir = computed(() => {
    const data = useAppStore().info?.paths.data;
    return data ? `${data}\\www` : '';
  });

  function startTimer() {
    stopTimer();
    timer = window.setInterval(() => {
      elapsed.value = Math.floor((Date.now() - startedAt.value) / 1000);
    }, 1000);
  }
  function stopTimer() {
    if (timer != null) {
      window.clearInterval(timer);
      timer = null;
    }
  }

  async function loadCatalog(): Promise<void> {
    if (catalog.value.length || catalogLoading.value) return;
    catalogLoading.value = true;
    catalogError.value = '';
    try {
      catalog.value = await api.scaffoldCatalog();
    } catch (e) {
      catalogError.value = errText(e);
    } finally {
      catalogLoading.value = false;
    }
  }

  /** 未手动改过镜像源时，跟随设置中的 composer_mirror（设置加载 / 预检前同步）。 */
  function syncMirrorFromSettings() {
    if (mirrorTouched) return;
    const m = useAppStore().settings?.composer_mirror;
    if (m) form.mirror = m;
    else if (!form.mirror) form.mirror = 'auto';
  }

  /** 用户手动选择镜像源（本次创建生效，不改设置）。 */
  function markMirrorTouched() {
    mirrorTouched = true;
  }

  /** 用全局设置填充默认值（不覆盖用户已改内容；镜像源在未手动改过时始终跟随设置）。 */
  function ensureDefaults() {
    const settings = useAppStore().settings;
    if (!form.phpVersion) form.phpVersion = settings?.default_php ?? '8.3';
    if (!form.parentDir) form.parentDir = defaultParentDir.value;
    syncMirrorFromSettings();
  }

  function selectFramework(id: string) {
    form.framework = id;
    const spec = catalog.value.find((f) => f.id === id);
    if (spec && !spec.supports_database) {
      if (form.createDatabase) {
        form.createDatabase = false;
        dbAutoDisabled = true;
      }
    } else if (spec && spec.supports_database && dbAutoDisabled) {
      form.createDatabase = true;
      dbAutoDisabled = false;
    }
  }

  /** 名称/标识/域名/库名联动（仅在对应字段未被手动修改时）。 */
  function syncDerivedFields() {
    if (!form.slugTouched) form.slug = scaffoldSlugify(form.name || 'site');
    if (!form.hostTouched) form.host = `${form.slug || 'my-app'}.test`;
    if (!form.dbNameTouched) form.dbName = (form.slug || 'my_app').replace(/-/g, '_');
  }

  function markSlugTouched() {
    form.slugTouched = true;
  }
  function resetAutoSlug() {
    form.slugTouched = false;
    syncDerivedFields();
  }
  function resetAutoHost() {
    form.hostTouched = false;
    syncDerivedFields();
  }
  function resetAutoDbName() {
    form.dbNameTouched = false;
    syncDerivedFields();
  }
  function restoreDefaultParent() {
    form.parentDir = defaultParentDir.value;
    preflightStale.value = true;
  }

  function buildRequest(): ScaffoldRequest {
    const spec = selectedSpec.value;
    const isWeb = !spec || spec.kind === 'web';
    const supportsDb = !!spec?.supports_database;
    const port = String(form.listenPort ?? '').trim();
    const portNum = /^\d+$/.test(port) ? Number(port) : null;
    return {
      framework: form.framework,
      name: form.name.trim(),
      site_id: form.slugTouched ? form.slug.trim() : null,
      parent_dir: form.parentDir.trim() || null,
      address_mode: isWeb ? form.addressMode : 'port',
      host: isWeb && form.addressMode === 'hosts' && form.hostTouched ? form.host.trim() || null : null,
      listen_port: (!isWeb || form.addressMode === 'port') && portNum && portNum > 0 ? portNum : null,
      php_version: form.phpVersion,
      group: isWeb ? form.group.trim() || null : null,
      create_database: isWeb && supportsDb && form.createDatabase,
      db_engine: isWeb && supportsDb && form.createDatabase && form.dbEngine ? form.dbEngine : null,
      db_name:
        isWeb && supportsDb && form.createDatabase && form.dbNameTouched
          ? form.dbName.trim() || null
          : null,
      mirror: form.mirror || null,
    };
  }

  function markPreflightStale() {
    if (step.value !== 2 && step.value !== 3) return;
    preflightStale.value = true;
  }

  async function runPreflight(): Promise<ScaffoldPreflight | null> {
    if (phase.value === 'creating') return preflight.value;
    syncMirrorFromSettings();
    const seq = ++preflightSeq;
    phase.value = 'preflighting';
    preflightError.value = '';
    try {
      const p = await api.scaffoldPreflight(buildRequest());
      if (seq !== preflightSeq) return preflight.value;
      preflight.value = p;
      preflightStale.value = false;
      phase.value = 'ready';
      return p;
    } catch (e) {
      if (seq !== preflightSeq) return preflight.value;
      preflight.value = null;
      preflightError.value = errText(e);
      phase.value = 'ready';
      return null;
    }
  }

  function resetTaskState() {
    report.value = null;
    taskRequest.value = null;
    failureMessage.value = '';
    attempts.value = [];
    logs.value = [];
    taskId.value = '';
    progressPhase.value = 'prepare';
    progressPercent.value = null;
    progressMessage.value = '';
    cancelling.value = false;
  }

  /** 用最终报告落盘前端终态（create() 返回、或刷新后从任务快照恢复时共用）。 */
  function applyReport(rep: ScaffoldReport, emitToast = true) {
    const app = useAppStore();
    report.value = rep;
    if (rep.task_id) taskId.value = rep.task_id;
    attempts.value = rep.attempts ?? [];
    if (rep.log_tail && logs.value.length === 0) {
      // 报告里的 log_tail 是纯文本（兼容旧报告）：回退分类出语义标签
      logs.value = plainTextToLogLines(rep.log_tail).slice(-500);
    }
    progressPhase.value = rep.cancelled
      ? 'cancelled'
      : rep.ok
        ? 'done'
        : (rep.failed_phase ?? 'failed');
    progressPercent.value = rep.ok ? 100 : null;
    progressMessage.value = rep.message;
    stopTimer();
    cancelling.value = false;
    if (rep.cancelled) {
      phase.value = 'cancelled';
    } else if (rep.ok) {
      phase.value = 'succeeded';
      if (emitToast) app.toast('success', '项目创建成功', `${rep.framework_name} · ${rep.root}`);
    } else if (rep.partial) {
      phase.value = 'partial';
      if (emitToast) app.toast('warn', '项目已创建，但站点登记失败', rep.message);
    } else {
      phase.value = 'failed';
      if (emitToast) app.toast('error', '创建失败', rep.message);
    }
  }

  async function refreshAfterCreate() {
    const app = useAppStore();
    const sites = useSitesStore();
    const runtimes = useRuntimesStore();
    await Promise.allSettled([sites.refresh(), app.refreshHosts(), runtimes.refresh()]);
  }

  async function create(): Promise<ScaffoldReport | null> {
    if (phase.value === 'creating') return null;
    const app = useAppStore();
    resetTaskState();
    phase.value = 'creating';
    startedAt.value = Date.now();
    elapsed.value = 0;
    startTimer();
    localCreate = true;
    try {
      const rep = await api.scaffoldCreate(buildRequest());
      applyReport(rep);
      await refreshAfterCreate();
      return rep;
    } catch (e) {
      failureMessage.value = errText(e);
      progressPhase.value = 'failed';
      progressMessage.value = failureMessage.value;
      phase.value = 'failed';
      stopTimer();
      cancelling.value = false;
      app.toast('error', '创建失败', failureMessage.value);
      return null;
    } finally {
      localCreate = false;
      stopTimer();
      cancelling.value = false;
    }
  }

  async function cancel(): Promise<void> {
    if (phase.value !== 'creating' || cancelling.value) return;
    cancelling.value = true;
    try {
      const res = await api.scaffoldCancel(taskId.value || '');
      progressMessage.value = res.message || '正在取消…';
      preflightStale.value = true;
    } catch (e) {
      cancelling.value = false;
      useAppStore().toast('warn', '无法取消', errText(e));
    }
  }

  /** 非本页面 create() 驱动（如刷新后恢复）时，用终态事件触发拉取快照并落终态。 */
  async function convergeFromSnapshot() {
    if (converging) return;
    converging = true;
    try {
      for (let i = 0; i < 40; i++) {
        const snap = await api.scaffoldTask();
        if (!snap) break;
        if (snap.status !== 'running') {
          if (snap.report) {
            applyReport(snap.report, false);
            await refreshAfterCreate();
            useAppStore().toast(
              snap.report.ok ? 'success' : snap.report.cancelled ? 'warn' : 'error',
              snap.report.ok ? '项目创建成功' : snap.report.cancelled ? '已取消创建' : '创建失败',
              snap.report.message,
            );
          } else {
            stopTimer();
            cancelling.value = false;
            phase.value = 'failed';
            failureMessage.value = snap.message || '任务状态无法恢复';
          }
          return;
        }
        await new Promise((r) => window.setTimeout(r, 300));
      }
    } catch {
      /* 读取快照失败时保持现状，允许用户手动返回 */
    } finally {
      converging = false;
    }
  }

  function handleProgress(p: ScaffoldProgress) {
    if (phase.value !== 'creating') return;
    if (taskId.value && p.task_id !== taskId.value) return;
    if (!taskId.value) taskId.value = p.task_id;
    progressPhase.value = p.phase;
    progressPercent.value = p.percent ?? null;
    progressMessage.value = p.message || '';
    if (['done', 'failed', 'cancelled'].includes(p.phase) && !localCreate) {
      void convergeFromSnapshot();
    }
  }

  /** 流式输出：按后端给出的语义标签入队（不再把 stderr 一律标成 `[err]`）。 */
  function handleOutput(o: ScaffoldOutput) {
    if (phase.value !== 'creating') return;
    if (taskId.value && o.task_id !== taskId.value) return;
    if (!taskId.value) taskId.value = o.task_id;
    // 旧后端事件可能没有 tag：按行内容回退分类
    const tag = o.tag || classifyPlainLogLine(o.line);
    logs.value.push({ tag, text: o.line });
    if (logs.value.length > 500) logs.value.splice(0, logs.value.length - 500);
  }

  /** 页面重新进入时恢复仍在运行的任务（例如刷新/重新打开页面）。 */
  async function restoreTask(): Promise<void> {
    if (phase.value === 'creating') return;
    try {
      const snap = await api.scaffoldTask();
      if (!snap) return;
      if (snap.status === 'running') {
        resetTaskState();
        taskRequest.value = snap.request ?? null;
        taskId.value = snap.task_id;
        progressPhase.value = snap.phase;
        progressPercent.value = snap.percent;
        progressMessage.value = snap.message;
        // 快照 log_tail 已是带标签的结构化日志行，直接恢复
        logs.value = (snap.log_tail ?? []).slice(-500);
        phase.value = 'creating';
        // 用后端记录的任务开始时间修正已用时（而不是从 0 重新计时）
        startedAt.value = snap.started_at_ms > 0 ? snap.started_at_ms : Date.now();
        elapsed.value = Math.max(0, Math.floor((Date.now() - startedAt.value) / 1000));
        startTimer();
        return;
      }
      // 刷新/重载期间任务已结束：用快照中的报告恢复终态面板（「再创建一个」已消费的旧任务不再重放）
      if (snap.report && phase.value === 'idle' && snap.task_id !== ignoredTaskId) {
        resetTaskState();
        taskRequest.value = snap.request ?? null;
        taskId.value = snap.task_id;
        logs.value = (snap.log_tail ?? []).slice(-500);
        applyReport(snap.report, false);
        step.value = 3;
      }
    } catch {
      /* 非 Tauri 环境忽略 */
    }
  }

  /** 「再创建一个」：保留框架与运行环境偏好，清空名称类字段与结果。 */
  function resetForNew() {
    const spec = selectedSpec.value;
    // 已消费当前任务的终态：之后重新进入页面时不再用旧快照重放结果面板
    if (taskId.value) ignoredTaskId = taskId.value;
    form.name = '';
    form.slug = '';
    form.slugTouched = false;
    form.host = '';
    form.hostTouched = false;
    form.listenPort = '';
    form.group = '';
    form.dbName = '';
    form.dbNameTouched = false;
    form.createDatabase = spec?.supports_database ?? true;
    // 镜像源回到「跟随设置」状态
    mirrorTouched = false;
    syncMirrorFromSettings();
    step.value = 1;
    phase.value = 'idle';
    preflight.value = null;
    preflightError.value = '';
    preflightStale.value = false;
    resetTaskState();
    stopTimer();
    elapsed.value = 0;
  }

  /** 「返回修改」：保留全部输入，回到设置步骤并使预检过期。 */
  function backToEdit() {
    preflightStale.value = true;
    phase.value = 'ready';
    step.value = 2;
  }

  /** 应用启动/进入页面时初始化（不覆盖已有草稿）。 */
  async function ensureReady() {
    await loadCatalog();
    ensureDefaults();
  }
  return {
    catalog,
    catalogLoading,
    catalogError,
    step,
    phase,
    form,
    preflight,
    preflightError,
    preflightStale,
    taskId,
    progressPhase,
    progressPercent,
    progressMessage,
    logs,
    elapsed,
    report,
    taskRequest,
    failureMessage,
    attempts,
    cancelling,
    selectedSpec,
    creating,
    busy,
    defaultParentDir,
    loadCatalog,
    ensureDefaults,
    ensureReady,
    syncMirrorFromSettings,
    markMirrorTouched,
    selectFramework,
    syncDerivedFields,
    markSlugTouched,
    resetAutoSlug,
    resetAutoHost,
    resetAutoDbName,
    restoreDefaultParent,
    buildRequest,
    markPreflightStale,
    runPreflight,
    create,
    cancel,
    handleProgress,
    handleOutput,
    restoreTask,
    resetForNew,
    backToEdit,
  };
});
