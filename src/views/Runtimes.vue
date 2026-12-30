<script setup lang="ts">
import { computed, onMounted, reactive, ref, watch } from 'vue';
import { open } from '@tauri-apps/plugin-dialog';
import Icon from '../components/Icon.vue';
import BrandIcon from '../components/BrandIcon.vue';
import StatusBadge from '../components/StatusBadge.vue';
import VcredistPrompt from '../components/VcredistPrompt.vue';
import { useAppStore } from '../stores/app';
import { useRuntimesStore } from '../stores/runtimes';
import { api } from '../api/ipc';
import { vcredistStage } from '../utils/vcredist';
import { confirmAction } from '../utils/confirm';
import {
  RUNTIME_LABELS,
  errText,
  formatBytes,
  type PhpExtension,
  type PhpVersion,
  type RuntimeConfigFile,
  type RuntimeConfigGroup,
  type RuntimeStatus,
} from '../types/models';

const app = useAppStore();
const runtimes = useRuntimesStore();

const ORDER = [
  'php',
  'nginx',
  'apache',
  'mysql',
  'mariadb',
  'redis',
  'composer',
  'phpmyadmin',
  'nssm',
  'vcredist',
];

// 运行时分类（横向导航栏）：全部 / PHP / Web 服务器 / 数据库 / Redis / 工具 / 系统环境
const CATEGORIES: { id: string; label: string; groups: string[] }[] = [
  { id: 'all', label: '全部', groups: [] },
  { id: 'php', label: 'PHP', groups: ['php'] },
  { id: 'web', label: 'Web 服务器', groups: ['nginx', 'apache'] },
  { id: 'db', label: '数据库', groups: ['mysql', 'mariadb'] },
  { id: 'redis', label: 'Redis', groups: ['redis'] },
  { id: 'tools', label: '工具', groups: ['composer', 'phpmyadmin'] },
  { id: 'system', label: '系统环境', groups: ['nssm', 'vcredist'] },
  { id: 'config', label: '配置', groups: [] },
];
const activeCategory = ref('all');

const phpVersions = ref<PhpVersion[]>([]);
// 卸载 / 本地导入等长任务状态保存在 runtimes store，切换页面后不丢失、返回页面仍显示进行中
// 正在取消安装的行
const cancelling = ref<Record<string, boolean>>({});
// 应用内输入弹窗（替代不可靠的 window.prompt，用于本地导入时输入版本键）
const promptModal = reactive({
  open: false,
  title: '',
  message: '',
  placeholder: '',
  value: '',
  resolve: null as null | ((v: string | null) => void),
});

function askText(title: string, message: string, initial = '', placeholder = ''): Promise<string | null> {
  return new Promise((resolve) => {
    promptModal.title = title;
    promptModal.message = message;
    promptModal.placeholder = placeholder;
    promptModal.value = initial;
    promptModal.resolve = resolve;
    promptModal.open = true;
  });
}
function promptConfirm() {
  const r = promptModal.resolve;
  promptModal.open = false;
  promptModal.resolve = null;
  r?.(promptModal.value);
}
function promptCancel() {
  const r = promptModal.resolve;
  promptModal.open = false;
  promptModal.resolve = null;
  r?.(null);
}

const extModal = reactive({
  open: false,
  version: '',
  loading: false,
  list: [] as PhpExtension[],
  toggling: '',
  peclName: '',
  peclVersion: '',
});

// 配置页：已安装组件的配置文件
const CONFIG_CATS = [
  { id: 'php', label: 'PHP', icon: 'terminal' },
  { id: 'web', label: 'Web 服务器', icon: 'runtimes' },
  { id: 'db', label: '数据库', icon: 'dashboard' },
  { id: 'redis', label: 'Redis', icon: 'runtimes' },
  { id: 'tools', label: '工具', icon: 'settings' },
  { id: 'system', label: '系统环境', icon: 'settings' },
];
const configGroups = ref<RuntimeConfigGroup[]>([]);
const configLoading = ref(false);
const cfgModal = reactive({
  open: false,
  runtimeId: '',
  version: '',
  fileId: '',
  title: '',
  path: '',
  content: '',
  customized: false,
  busy: false,
});
// 下载源编辑弹窗（修改单个运行时版本的下载地址）
const srcModal = reactive({
  open: false,
  key: '',
  label: '',
  url: '',
  customized: false,
  saving: false,
});

// 下载源地址很长：表格里缩略为主机名（完整地址见悬停提示与「修改」弹窗）
function shortSourceUrl(url: string): string {
  try {
    const u = new URL(url);
    return u.pathname && u.pathname !== '/' ? `${u.host}/…` : u.host;
  } catch {
    return url.length > 28 ? `${url.slice(0, 26)}…` : url;
  }
}

function openSourceEditor(r: RuntimeStatus) {
  srcModal.key = `${r.id}:${r.version}`;
  srcModal.label = versionLabel(r);
  srcModal.url = r.download_url;
  srcModal.customized = r.download_customized;
  srcModal.open = true;
}

async function saveSource(reset = false) {
  if (srcModal.saving) return;
  const url = reset ? '' : srcModal.url.trim();
  if (!reset) {
    if (!/^https:\/\/[^\s]+$/.test(url)) {
      app.toast('error', '下载源地址无效', '请填写以 https:// 开头且不含空格的完整下载链接');
      return;
    }
  }
  srcModal.saving = true;
  try {
    const next: Record<string, string> = { ...(app.settings?.download_sources ?? {}) };
    if (reset || !url) delete next[srcModal.key];
    else next[srcModal.key] = url;
    const ok = await app.saveSettings({ download_sources: next });
    if (ok) {
      srcModal.open = false;
      await runtimes.refresh();
    }
  } finally {
    srcModal.saving = false;
  }
}

const configCategories = computed(() =>
  CONFIG_CATS.map((c) => ({
    ...c,
    groups: configGroups.value.filter((g) => g.category === c.id),
  })).filter((c) => c.groups.length > 0),
);

onMounted(async () => {
  await runtimes.refresh();
  await loadPhpVersions();
});

async function loadPhpVersions() {
  try {
    phpVersions.value = await api.phpListVersions();
  } catch (e) {
    app.toast('error', '读取 PHP 版本失败', errText(e));
  }
}

const groups = computed(() => {
  const map = new Map<string, RuntimeStatus[]>();
  for (const r of runtimes.list) {
    const g = r.group || r.id;
    if (!map.has(g)) map.set(g, []);
    map.get(g)!.push(r);
  }
  const keys = [...ORDER.filter((k) => map.has(k)), ...Array.from(map.keys()).filter((k) => !ORDER.includes(k))];
  return keys.map((g) => {
    const items = map.get(g)!;
    return { id: g, label: RUNTIME_LABELS[g] ?? g, desc: items[0]?.description ?? '', items };
  });
});

const visibleGroups = computed(() => {
  const cat = CATEGORIES.find((c) => c.id === activeCategory.value);
  if (!cat || cat.id === 'all') return groups.value;
  if (cat.id === 'config') return [];
  return groups.value
    .filter((g) => cat.groups.includes(g.id))
    .sort((a, b) => cat.groups.indexOf(a.id) - cat.groups.indexOf(b.id));
});

function needsVersion(id: string): boolean {
  return id === 'php' || id === 'mysql';
}

function versionLabel(r: RuntimeStatus): string {
  if (r.id === 'php') return `PHP ${r.version}`;
  if (r.id === 'mysql') return `MySQL ${r.version}`;
  return r.version;
}

async function loadConfigGroups() {
  configLoading.value = true;
  try {
    configGroups.value = await api.runtimeConfigCatalog();
  } catch (e) {
    app.toast('error', '读取配置文件失败', errText(e));
  } finally {
    configLoading.value = false;
  }
}

function selectCategory(id: string) {
  activeCategory.value = id;
  if (id === 'config') loadConfigGroups();
}

async function refreshCurrent() {
  if (activeCategory.value === 'config') {
    await loadConfigGroups();
  } else {
    await runtimes.refresh();
    await loadPhpVersions();
  }
}

async function revealConfigPath(path: string) {
  try {
    await api.appRevealPath(path);
  } catch (e) {
    app.toast('error', '无法打开文件位置', errText(e));
  }
}

async function openConfigEditor(g: RuntimeConfigGroup, f: RuntimeConfigFile) {
  try {
    const c = await api.runtimeConfigRead(g.runtime_id, g.version, f.id);
    cfgModal.runtimeId = g.runtime_id;
    cfgModal.version = g.version;
    cfgModal.fileId = f.id;
    cfgModal.title = `${g.runtime_label} ${g.version} · ${f.title}`;
    cfgModal.path = c.path;
    cfgModal.content = c.content;
    cfgModal.customized = c.customized;
    cfgModal.open = true;
  } catch (e) {
    app.toast('error', '读取配置文件失败', errText(e));
  }
}

async function saveConfigFile() {
  if (cfgModal.busy) return;
  cfgModal.busy = true;
  try {
    const c = await api.runtimeConfigSave(
      cfgModal.runtimeId,
      cfgModal.version,
      cfgModal.fileId,
      cfgModal.content,
    );
    cfgModal.content = c.content;
    cfgModal.customized = c.customized;
    app.toast('success', '配置文件已保存', '重启对应服务后生效');
    await loadConfigGroups();
  } catch (e) {
    app.toast('error', '保存配置文件失败', errText(e));
  } finally {
    cfgModal.busy = false;
  }
}

async function resetConfigFile() {
  if (cfgModal.busy || !cfgModal.customized) return;
  const ok = await confirmAction('恢复为自动生成的默认配置？当前自定义内容将被覆盖。', {
    title: '恢复默认配置',
    okLabel: '恢复默认',
    cancelLabel: '取消',
  });
  if (!ok) return;
  cfgModal.busy = true;
  try {
    const c = await api.runtimeConfigReset(
      cfgModal.runtimeId,
      cfgModal.version,
      cfgModal.fileId,
    );
    cfgModal.content = c.content;
    cfgModal.customized = c.customized;
    app.toast('success', '已恢复默认配置');
    await loadConfigGroups();
  } catch (e) {
    app.toast('error', '恢复默认配置失败', errText(e));
  } finally {
    cfgModal.busy = false;
  }
}

function rowKey(r: RuntimeStatus): string {
  return `${r.id}:${r.version}`;
}

function progressOf(r: RuntimeStatus) {
  const p = runtimes.progress[r.id];
  if (!r.installing || !p) return null;
  const pct = p.total && p.total > 0 ? Math.min(100, Math.round((p.received / p.total) * 100)) : null;
  return { ...p, pct };
}

function phaseLabel(phase: string): string {
  switch (phase) {
    case 'download':
      return '下载中';
    case 'verify':
      return '校验中';
    case 'extract':
      return '解压中';
    default:
      return phase;
  }
}

async function install(r: RuntimeStatus) {
  if (r.installing) return;
  await runtimes.install(r.id, needsVersion(r.id) ? r.version : null);
}

async function cancelInstall(r: RuntimeStatus) {
  const key = rowKey(r);
  if (cancelling.value[key]) return;
  cancelling.value[key] = true;
  try {
    const ok = await api.runtimeCancelInstall(r.id, needsVersion(r.id) ? r.version : null);
    if (ok) {
      app.toast('info', '正在取消安装', '已请求取消，安装将尽快停止并恢复为未安装状态');
    } else {
      app.toast('warn', '没有可取消的安装任务');
      await runtimes.refresh();
    }
  } catch (e) {
    app.toast('error', '取消安装失败', errText(e));
  } finally {
    delete cancelling.value[key];
  }
}

async function uninstall(r: RuntimeStatus) {
  const key = rowKey(r);
  if (runtimes.uninstalling[key]) return;
  const label = `${RUNTIME_LABELS[r.id] ?? r.id} ${r.version}`;
  // 必须 await 原生确认框：用户点「取消」或关闭对话框时不执行任何卸载/刷新操作
  const ok = await confirmAction(
    `确认卸载 ${label}？\n\n将删除已安装的运行时文件（数据目录与配置保留），相关服务需先停止。`,
    { title: '卸载运行时', okLabel: '卸载', cancelLabel: '取消' },
  );
  if (!ok) return;
  // 状态（runtimes.uninstalling）在 store 中维护：切换页面后卸载继续，返回时仍显示「卸载中…」
  const done = await runtimes.uninstall(r.id, needsVersion(r.id) ? r.version : null, key);
  if (done) await loadPhpVersions();
}

async function importLocal(r: RuntimeStatus) {
  try {
    const picked = await open({
      multiple: false,
      title: `选择 ${RUNTIME_LABELS[r.id] ?? r.id} 本地压缩包 / 文件`,
      filters: [{ name: '压缩包或二进制', extensions: ['zip', 'phar', 'php', 'dll', 'exe', 'nupkg'] }],
    });
    if (typeof picked !== 'string') return;
    let version: string | null = null;
    if (needsVersion(r.id)) {
      const msg =
        r.id === 'mysql'
          ? '请输入 MySQL 版本（5.7 或 8.4）：'
          : '请输入版本键（PHP 如 8.3），留空则从文件名自动推断：';
      version = await askText(
        `本地导入 ${RUNTIME_LABELS[r.id] ?? r.id}`,
        msg,
        r.version,
        r.id === 'mysql' ? '例如 5.7' : '例如 8.3',
      );
      if (version === null) return;
      version = version.trim() || null;
    }
    const rep = await runtimes.importLocal(r.id, picked, version);
    if (rep) await loadPhpVersions();
  } catch (e) {
    app.toast('error', '本地导入失败', errText(e));
  }
}

async function loadExtensions() {
  extModal.loading = true;
  try {
    extModal.list = await api.phpExtensionCatalog(extModal.version);
  } catch (e) {
    app.toast('error', '读取扩展列表失败', errText(e));
  } finally {
    extModal.loading = false;
  }
}

async function openExtModal(version: string) {
  extModal.version = version;
  extModal.list = [];
  extModal.toggling = '';
  extModal.peclName = '';
  extModal.peclVersion = '';
  extModal.open = true;
  await loadExtensions();
}

const recommendedExts = computed(() => extModal.list.filter((e) => e.recommended));
const otherExts = computed(() => extModal.list.filter((e) => !e.recommended));

/** 当前扩展安装任务（全局 store：切换页面后安装继续、仍可查看进度，且不能重复触发） */
const activeExtTask = computed(() => Object.values(runtimes.extTasks)[0] ?? null);
const peclInstalling = computed(() => activeExtTask.value?.source === 'pecl');

type InstallPhase = 'resolving' | 'downloading' | 'extracting' | 'enabling' | 'installing';
interface InstallState {
  title: string;
  version: string;
  phase: InstallPhase;
  percent: number | null;
  detail: string;
}

/** 当前扩展安装进度（常用扩展与 PECL 安装共用下载进度事件） */
const installState = computed<InstallState | null>(() => {
  const t = activeExtTask.value;
  if (!t) return null;
  const p = runtimes.progress[`ext:${t.version}:${t.name}`];
  let phase: InstallPhase = 'installing';
  let percent: number | null = null;
  let detail = '正在准备…';
  if (p?.phase === 'resolve') {
    phase = 'resolving';
    detail = '正在匹配当前 PHP 版本的官方构建…';
  } else if (p?.phase === 'download') {
    phase = 'downloading';
    if (p.total && p.total > 0) {
      percent = Math.min(100, Math.round((p.received / p.total) * 100));
      detail = `${formatBytes(p.received)} / ${formatBytes(p.total)}`;
    } else {
      detail = p.received > 0 ? `已下载 ${formatBytes(p.received)}` : '正在连接下载源…';
    }
  } else if (p?.phase === 'extract') {
    phase = 'extracting';
    detail = '解压并放置扩展 DLL…';
  } else if (p?.phase === 'enable') {
    phase = 'enabling';
    detail = '写入 php.ini 并重启 PHP 池…';
  }
  return { title: t.title, version: t.version, phase, percent, detail };
});

function installButtonText(name: string): string {
  const t = activeExtTask.value;
  const st = installState.value;
  if (!t || !st || t.source !== 'ext' || t.name !== name) return '下载安装';
  if (st.phase === 'downloading') {
    return st.percent != null ? `下载中 ${st.percent}%` : '下载中…';
  }
  if (st.phase === 'extracting') return '解压中…';
  if (st.phase === 'enabling') return '启用中…';
  return '安装中…';
}

async function toggleExt(item: PhpExtension, enable: boolean) {
  if (extModal.toggling) return;
  extModal.toggling = item.name;
  try {
    await api.phpToggleExtension(extModal.version, item.name, enable);
    item.enabled = enable;
    app.toast('success', enable ? `已启用 ${item.title}` : `已停用 ${item.title}`);
    await loadPhpVersions();
  } catch (e) {
    app.toast('error', '修改扩展失败', errText(e));
  } finally {
    extModal.toggling = '';
  }
}

async function installExt(item: PhpExtension) {
  if (activeExtTask.value) return;
  // 任务与进度在 runtimes store：离开运行时页后安装继续，悬浮进度条可见
  await runtimes.installExtension(extModal.version, item);
}

async function installPecl() {
  const name = extModal.peclName.trim().toLowerCase();
  if (!name || activeExtTask.value) return;
  if (!/^[a-z0-9_]{1,32}$/.test(name)) {
    app.toast('error', '扩展名不合法', '仅允许小写字母、数字与下划线，例如 xlswriter');
    return;
  }
  const res = await runtimes.installPecl(
    extModal.version,
    name,
    extModal.peclVersion.trim() || null,
  );
  if (res.ok) {
    extModal.peclName = '';
    extModal.peclVersion = '';
  }
}

// 扩展安装完成/失败（即使期间切换过页面）：刷新 PHP 版本，弹窗打开时同步扩展目录
watch(
  () => runtimes.extRev,
  async () => {
    await loadPhpVersions();
    if (extModal.open) await loadExtensions();
  },
);

// 卸载 / 本地导入完成（含离开页面后又返回的情况）：同步刷新 PHP 版本列表
watch(
  () => runtimes.opRev,
  () => {
    void loadPhpVersions();
  },
);

function sizeText(r: RuntimeStatus): string {
  if (!r.installed || !r.installed_at) return '';
  // 只显示到分钟，避免长日期在状态列换行
  const short = r.installed_at.length >= 16 ? r.installed_at.slice(0, 16) : r.installed_at;
  return `安装于 ${short}`;
}

/** VC++ 运行库自动下载+安装任务（全局 store，跨页面保持） */
const vcredistActive = computed(() => !!runtimes.vcredistSetup);
const vcredistStageInfo = computed(() => vcredistStage(runtimes.progress['vcredist'] ?? null));
/** VC++ 运行库是否真正安装到系统（以注册表检测为准，而非「安装包已下载」） */
const vcredistRuntimeInstalled = computed(() => app.prereq?.vcredist_ok ?? false);
</script>

<template>
  <div class="page">
    <div class="page-head">
      <div>
        <p>
          下载慢或安装失败时，可点击对应行的「本地导入」，选择已下载好的官方压缩包或安装文件（如 PHP、Redis、MySQL、phpMyAdmin 的压缩包或 Composer 安装文件）离线安装；文件无需改名。
        </p>
      </div>
      <span class="spacer" />
      <button
        class="btn"
        :disabled="activeCategory === 'config' ? configLoading : runtimes.loading"
        @click="refreshCurrent"
      ><Icon name="refresh" :size="14" /> 刷新</button>
    </div>

    <!-- 前置：VC++ 运行库（一次点击自动下载并安装，带进度动画） -->
    <VcredistPrompt />

    <!-- 横向分类导航栏 -->
    <div class="tabs" role="tablist">
      <button
        v-for="c in CATEGORIES"
        :key="c.id"
        type="button"
        role="tab"
        class="tab"
        :class="{ active: activeCategory === c.id }"
        :aria-selected="activeCategory === c.id"
        @click="selectCategory(c.id)"
      >
        {{ c.label }}
      </button>
    </div>

    <!-- 配置：已安装组件的配置文件 -->
    <div v-if="activeCategory === 'config'">
      <div v-if="configLoading && configGroups.length === 0" class="card">
        <div class="empty">正在读取配置文件…</div>
      </div>
      <div v-else-if="configGroups.length === 0" class="card">
        <div class="empty">尚未安装可配置的组件。</div>
      </div>
      <template v-else>
      <div v-for="cat in configCategories" :key="cat.id" class="card">
        <div class="card-title"><Icon :name="cat.icon" /> {{ cat.label }}</div>
        <div class="table-wrap" style="box-shadow: none">
          <table class="table">
            <thead>
              <tr>
                <th style="width: 220px">组件</th>
                <th>配置文件</th>
                <th style="width: 120px">状态</th>
                <th style="width: 120px">操作</th>
              </tr>
            </thead>
            <tbody>
              <template v-for="g in cat.groups" :key="`${g.runtime_id}:${g.version}`">
                <tr v-for="(f, fi) in g.files" :key="f.id">
                  <td v-if="fi === 0" :rowspan="g.files.length">
                    <div class="runtime-cell">
                      <BrandIcon :id="g.runtime_id" :size="16" />
                      <strong>{{ g.runtime_label }} {{ g.version }}</strong>
                    </div>
                    <div v-if="g.display_version !== g.version" class="tiny muted">
                      实际版本 {{ g.display_version }}
                    </div>
                  </td>
                  <td>
                    <div>{{ f.title }}</div>
                    <div
                      v-if="f.exists"
                      class="tiny link-path break mono"
                      title="在文件资源管理器中显示"
                      @click="revealConfigPath(f.path)"
                    >{{ f.path }}</div>
                    <div v-else class="tiny muted break mono">{{ f.path }}</div>
                  </td>
                  <td>
                    <span v-if="!f.exists" class="badge">未生成</span>
                    <span v-else-if="f.customized" class="badge badge-amber">已自定义</span>
                    <span v-else class="badge badge-green">默认</span>
                  </td>
                  <td>
                    <button v-if="f.exists" class="btn btn-sm" @click="openConfigEditor(g, f)">
                      <Icon name="edit" :size="13" /> 编辑
                    </button>
                    <span v-else class="tiny muted">启动服务后生成</span>
                  </td>
                </tr>
              </template>
            </tbody>
          </table>
        </div>
      </div>
      </template>
    </div>

    <div v-for="g in visibleGroups" :key="g.id" class="card">
      <div class="card-title">
        <BrandIcon :id="g.id" :size="18" /> {{ g.label }}
        <span class="spacer" />
        <span class="card-sub">{{ g.desc }}</span>
      </div>
      <div class="table-wrap" style="box-shadow: none">
        <table class="table">
          <thead>
            <tr>
              <th style="width: 170px">版本</th>
              <th style="width: 190px">状态</th>
              <th>目标路径</th>
              <th style="width: 320px">操作 / 进度</th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="r in g.items" :key="rowKey(r)">
              <td>
                <div class="mono"><strong>{{ versionLabel(r) }}</strong></div>
                <div v-if="r.display_version !== r.version" class="tiny muted">实际版本 {{ r.display_version }}</div>
              </td>
              <td>
                <div class="status-cell">
                  <StatusBadge
                    v-if="r.id === 'vcredist' ? vcredistActive || r.installing : r.installing"
                    state="installing"
                  />
                  <StatusBadge
                    v-else-if="r.id === 'vcredist'"
                    :state="vcredistRuntimeInstalled ? 'installed' : 'not_installed'"
                  />
                  <StatusBadge v-else :state="r.installed ? 'installed' : 'not_installed'" />
                  <div v-if="r.id !== 'vcredist' && sizeText(r)" class="installed-at">{{ sizeText(r) }}</div>
                </div>
              </td>
              <td class="tiny muted break mono">
                <div>{{ r.target.replace('{version}', r.version).replace('{php_version}', r.version) }}</div>
                <div class="rt-source">
                  <span class="rt-source-label">下载源</span>
                  <span class="rt-source-url" :title="r.download_url">{{ shortSourceUrl(r.download_url) }}</span>
                  <span v-if="r.download_customized" class="badge badge-amber tiny">自定义</span>
                  <button type="button" class="link-btn" @click="openSourceEditor(r)">修改</button>
                </div>
              </td>
              <td>
                <!-- VC++ 运行库：下载 → 静默安装自动任务进度（带循环动画与用时） -->
                <div v-if="r.id === 'vcredist' && vcredistActive" class="col" style="gap: 6px">
                  <div
                    class="progress"
                    :class="{ indeterminate: vcredistStageInfo.percent == null }"
                  >
                    <span
                      v-if="vcredistStageInfo.percent != null"
                      :style="{ width: vcredistStageInfo.percent + '%' }"
                    />
                  </div>
                  <div class="tiny muted vc-row-progress">
                    <span class="spin" aria-hidden="true" />
                    <span>{{ vcredistStageInfo.label }}</span>
                    <span class="vc-row-detail">{{ vcredistStageInfo.detail }}</span>
                    <span v-if="runtimes.vcredistSetup" class="vc-row-time">
                      已用时 {{ runtimes.vcredistSetup.elapsed }}s
                    </span>
                  </div>
                </div>
                <div v-else-if="r.installing" class="col" style="gap: 4px">
                  <div class="progress">
                    <span :style="{ width: (progressOf(r)?.pct ?? 10) + '%' }" />
                  </div>
                  <div class="row" style="gap: 8px; align-items: flex-start">
                    <div class="tiny muted" style="flex: 1; min-width: 0">
                      <template v-if="progressOf(r)">
                        {{ phaseLabel(progressOf(r)!.phase) }}
                        <template v-if="progressOf(r)!.phase === 'download'">
                          · {{ formatBytes(progressOf(r)!.received) }}<template v-if="progressOf(r)!.total"> / {{ formatBytes(progressOf(r)!.total!) }}（{{ progressOf(r)!.pct }}%）</template>
                        </template>
                      </template>
                      <template v-else>正在准备…</template>
                    </div>
                    <button
                      class="btn btn-sm btn-danger"
                      :disabled="!!cancelling[rowKey(r)]"
                      @click="cancelInstall(r)"
                    >
                      <span v-if="cancelling[rowKey(r)]" class="spin" />
                      {{ cancelling[rowKey(r)] ? '取消中…' : '取消安装' }}
                    </button>
                  </div>
                </div>
                <div v-else class="actions">
                  <!-- VC++ 运行库：单按钮「下载并安装」，自动下载后直接静默安装 -->
                  <template v-if="r.id === 'vcredist'">
                    <button class="btn btn-sm btn-primary" @click="runtimes.setupVcredist()">
                      <Icon name="download" :size="13" /> {{ r.installed ? '安装' : '下载并安装' }}
                    </button>
                    <button
                      class="btn btn-sm"
                      title="从本地文件导入 vc_redist.x64.exe"
                      :disabled="!!runtimes.importing[r.id]"
                      @click="importLocal(r)"
                    >
                      <span v-if="runtimes.importing[r.id]" class="spin" />
                      <Icon v-else name="upload" :size="13" />
                      {{ runtimes.importing[r.id] ? '导入中…' : '本地导入' }}
                    </button>
                  </template>
                  <template v-else>
                  <button v-if="!r.installed" class="btn btn-sm btn-primary" @click="install(r)">
                    <Icon name="download" :size="13" /> 安装
                  </button>
                  <button
                    v-if="r.installed"
                    class="btn btn-sm btn-danger"
                    :disabled="!!runtimes.uninstalling[rowKey(r)]"
                    @click="uninstall(r)"
                  >
                    <span v-if="runtimes.uninstalling[rowKey(r)]" class="spin" /><Icon v-else name="trash" :size="13" />
                    {{ runtimes.uninstalling[rowKey(r)] ? '卸载中…' : '卸载' }}
                  </button>
                  <button
                    class="btn btn-sm"
                    title="从本地压缩包 / 文件导入"
                    :disabled="!!runtimes.importing[r.id]"
                    @click="importLocal(r)"
                  >
                    <span v-if="runtimes.importing[r.id]" class="spin" />
                    <Icon v-else name="upload" :size="13" />
                    {{ runtimes.importing[r.id] ? '导入中…' : '本地导入' }}
                  </button>
                  <button
                    v-if="r.id === 'php' && r.installed"
                    class="btn btn-sm"
                    @click="openExtModal(r.version)"
                  >
                    <Icon name="settings" :size="13" /> 扩展
                  </button>
                  </template>
                </div>
              </td>
            </tr>
          </tbody>
        </table>
      </div>
    </div>

    <!-- 扩展管理弹窗 -->
    <div v-if="extModal.open" class="modal-mask" @click.self="extModal.open = false">
      <div class="modal ext-modal">
        <div class="modal-head">
          <span class="runtime-cell"><BrandIcon id="php" :size="16" /> PHP {{ extModal.version }} 扩展管理</span>
          <span class="spacer" />
          <button class="btn btn-sm" :disabled="extModal.loading || !!activeExtTask" @click="loadExtensions">
            <span v-if="extModal.loading" class="spin" /><Icon v-else name="refresh" :size="13" /> 刷新
          </button>
          <button class="btn btn-ghost btn-icon" @click="extModal.open = false"><Icon name="close" :size="14" /></button>
        </div>
        <!-- 扩展安装进度动画（常用扩展 / PECL 共用） -->
        <div v-if="installState" class="ext-install-panel">
          <div class="ext-install-head">
            <div class="ext-install-title">
              <span class="ext-install-spinner" aria-hidden="true" />
              <span>正在安装 <strong>{{ installState.title }}</strong></span>
              <span class="ext-install-ver">PHP {{ installState.version }}</span>
            </div>
            <span v-if="installState.percent != null" class="ext-install-pct">{{ installState.percent }}%</span>
          </div>
          <div class="ext-install-bar" :class="{ indeterminate: installState.percent == null }">
            <div
              v-if="installState.percent != null"
              class="ext-install-fill"
              :style="{ width: installState.percent + '%' }"
            />
          </div>
          <div class="ext-install-detail">{{ installState.detail }}</div>
        </div>
        <div class="modal-body">
          <div class="ext-tip">勾选启用、取消勾选停用；修改后立即生效，正在运行的 PHP 会自动重启。</div>

          <div class="ext-section-title">常用扩展 <span class="tiny muted">可按需下载安装</span></div>
          <div v-if="recommendedExts.length === 0" class="empty">{{ extModal.loading ? '正在读取扩展列表…' : '暂无扩展' }}</div>
          <div v-else class="ext-list">
            <div v-for="e in recommendedExts" :key="e.name" class="ext-item">
              <div class="ext-info">
                <div class="ext-name">
                  {{ e.title }}
                  <span v-if="e.version && e.installed" class="badge tiny">{{ e.version }}</span>
                </div>
                <div class="ext-desc">{{ e.description }}</div>
              </div>
              <div class="ext-action">
                <label v-if="e.installed" class="switch" :title="e.enabled ? '点击停用' : '点击启用'">
                  <input
                    type="checkbox"
                    :checked="e.enabled"
                    :disabled="!!extModal.toggling || !!activeExtTask"
                    @change="toggleExt(e, ($event.target as HTMLInputElement).checked)"
                  />
                  <span class="slider" />
                  <span class="ext-state">{{ e.enabled ? '已启用' : '未启用' }}</span>
                </label>
                <button
                  v-else-if="e.downloadable"
                  class="btn btn-sm btn-primary"
                  :disabled="!!activeExtTask"
                  @click="installExt(e)"
                >
                  <span
                    v-if="activeExtTask?.name === e.name && activeExtTask?.source === 'ext'"
                    class="spin"
                  />
                  <Icon v-else name="download" :size="13" />
                  {{
                    activeExtTask?.name === e.name && activeExtTask?.source === 'ext'
                      ? installButtonText(e.name)
                      : `下载安装${e.size ? ` (${formatBytes(e.size)})` : ''}`
                  }}
                </button>
                <span v-else class="tiny muted">当前版本暂不支持</span>
              </div>
            </div>
          </div>

          <div class="ext-section-title">
            从 PECL 安装其它扩展
            <span class="tiny muted">windows.php.net 官方 Windows 构建（如 xlswriter、protobuf、ds）</span>
          </div>
          <div class="pecl-row">
            <input
              v-model="extModal.peclName"
              class="input-sm pecl-name"
              type="text"
              placeholder="扩展名，例如 xlswriter"
              :disabled="!!activeExtTask"
              @keyup.enter="installPecl"
            />
            <input
              v-model="extModal.peclVersion"
              class="input-sm pecl-ver"
              type="text"
              placeholder="版本（可选）"
              :disabled="!!activeExtTask"
              @keyup.enter="installPecl"
            />
            <button
              class="btn btn-sm btn-primary"
              :disabled="!!activeExtTask || !extModal.peclName.trim()"
              @click="installPecl"
            >
              <span v-if="peclInstalling" class="spin" />
              <Icon v-else name="download" :size="13" />
              {{ peclInstalling ? '安装中…' : '从 PECL 安装' }}
            </button>
          </div>
          <div class="tiny muted pecl-tip">
            自动匹配当前 PHP {{ extModal.version }}（NTS x64）的官方 DLL，下载到 ext 目录并启用；Zend 扩展（如 xdebug）请使用上方常用扩展。
          </div>

          <div class="ext-section-title">已内置扩展</div>
          <div v-if="otherExts.length === 0" class="empty">暂无其它扩展</div>
          <div v-else class="ext-grid">
            <label v-for="e in otherExts" :key="e.name" class="checkbox">
              <input
                type="checkbox"
                :checked="e.enabled"
                :disabled="!e.installed || !!extModal.toggling || !!activeExtTask"
                @change="toggleExt(e, ($event.target as HTMLInputElement).checked)"
              />
              <span>{{ e.title }}</span>
              <span v-if="e.bundled" class="badge tiny">默认</span>
            </label>
          </div>
        </div>
        <div class="modal-foot">
          <button class="btn btn-primary" @click="extModal.open = false">完成</button>
        </div>
      </div>
    </div>

    <!-- 配置文件编辑弹窗 -->
    <div v-if="cfgModal.open" class="modal-mask" @click.self="cfgModal.open = false">
      <div class="modal cfg-modal">
        <div class="modal-head">
          <span>{{ cfgModal.title }}</span>
          <span class="spacer" />
          <button class="btn btn-ghost btn-icon" @click="cfgModal.open = false"><Icon name="close" :size="14" /></button>
        </div>
        <div class="modal-body">
          <div
            class="tiny link-path break mono cfg-path"
            title="在文件资源管理器中显示"
            @click="revealConfigPath(cfgModal.path)"
          >{{ cfgModal.path }}</div>
          <div class="tiny muted cfg-tip">保存后重启对应服务生效；自定义内容不会被自动覆盖。</div>
          <textarea v-model="cfgModal.content" class="code-editor" spellcheck="false" />
        </div>
        <div class="modal-foot">
          <button
            class="btn btn-sm"
            :disabled="cfgModal.busy || !cfgModal.customized"
            @click="resetConfigFile"
          >
            恢复默认
          </button>
          <span class="spacer" />
          <button class="btn" :disabled="cfgModal.busy" @click="cfgModal.open = false">取消</button>
          <button class="btn btn-primary" :disabled="cfgModal.busy" @click="saveConfigFile">
            <span v-if="cfgModal.busy" class="spin" /> 保存
          </button>
        </div>
      </div>
    </div>

    <!-- 下载源编辑弹窗 -->
    <div v-if="srcModal.open" class="modal-mask" @click.self="srcModal.open = false">
      <div class="modal" style="max-width: 620px">
        <div class="modal-head">
          <span>修改下载源 · {{ srcModal.label }}</span>
          <span class="spacer" />
          <button class="btn btn-ghost btn-icon" @click="srcModal.open = false"><Icon name="close" :size="14" /></button>
        </div>
        <div class="modal-body">
          <div class="alert alert-warn" style="margin-bottom: 12px">
            <Icon name="warning" :size="16" />
            <div>
              <strong>非必要请勿修改下载链接。</strong>
              请仅填写可信的官方地址或自建镜像；使用非官方链接存在安全风险。程序仍会按官方 SHA-256 校验文件，校验不通过会拒绝安装。
            </div>
          </div>
          <div class="field">
            <label>下载地址（完整 https 链接）</label>
            <input
              v-model="srcModal.url"
              type="text"
              class="mono"
              placeholder="https://…"
              spellcheck="false"
              :disabled="srcModal.saving"
              @keyup.enter="saveSource(false)"
            />
            <span class="hint">修改后仅影响 {{ srcModal.label }} 的下载；恢复默认即使用内置清单中的官方地址。</span>
          </div>
        </div>
        <div class="modal-foot">
          <button
            v-if="srcModal.customized"
            class="btn btn-sm"
            :disabled="srcModal.saving"
            @click="saveSource(true)"
          >
            恢复默认下载源
          </button>
          <span class="spacer" />
          <button class="btn" :disabled="srcModal.saving" @click="srcModal.open = false">取消</button>
          <button class="btn btn-primary" :disabled="srcModal.saving" @click="saveSource(false)">
            <span v-if="srcModal.saving" class="spin" /> 保存
          </button>
        </div>
      </div>
    </div>

    <!-- 应用内输入弹窗（本地导入版本键） -->
    <div v-if="promptModal.open" class="modal-mask" @click.self="promptCancel">
      <div class="modal" style="max-width: 480px">
        <div class="modal-head">
          <span>{{ promptModal.title }}</span>
          <span class="spacer" />
          <button class="btn btn-ghost btn-icon" @click="promptCancel"><Icon name="close" :size="14" /></button>
        </div>
        <div class="modal-body">
          <div class="small muted" style="margin-bottom: 8px">{{ promptModal.message }}</div>
          <input
            v-model="promptModal.value"
            type="text"
            :placeholder="promptModal.placeholder"
            @keyup.enter="promptConfirm"
          />
        </div>
        <div class="modal-foot">
          <span class="spacer" />
          <button class="btn" @click="promptCancel">取消</button>
          <button class="btn btn-primary" @click="promptConfirm">确定</button>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.rt-source {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-top: 4px;
  font-family: inherit;
  max-width: 100%;
  min-width: 0;
}
.rt-source-label {
  flex-shrink: 0;
  font-size: 11px;
  color: var(--text-3);
}
.rt-source-url {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-family: var(--mono);
  font-size: 11px;
  color: var(--text-2);
}
.rt-source .link-btn {
  flex-shrink: 0;
}
.link-btn {
  border: 0;
  background: transparent;
  color: var(--primary);
  font: inherit;
  font-size: 11.5px;
  cursor: pointer;
  padding: 0 2px;
}
.link-btn:hover {
  text-decoration: underline;
}
.pecl-row {
  display: flex;
  gap: 8px;
  flex-wrap: wrap;
}
.pecl-name {
  flex: 1;
  min-width: 160px;
}
.pecl-ver {
  width: 130px;
}
.pecl-tip {
  margin-top: 6px;
}

/* ---------- 扩展安装进度动画 ---------- */
.ext-install-panel {
  padding: 12px 18px 13px;
  border-bottom: 1px solid var(--glass-divider, rgba(15, 23, 42, 0.07));
  background: linear-gradient(180deg, rgba(37, 99, 235, 0.08), rgba(37, 99, 235, 0.015));
  flex-shrink: 0;
}
.ext-install-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
}
.ext-install-title {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 13px;
  min-width: 0;
}
.ext-install-ver {
  font-size: 11px;
  color: var(--primary, #2563eb);
  background: rgba(37, 99, 235, 0.1);
  padding: 1px 7px;
  border-radius: 999px;
  flex-shrink: 0;
}
.ext-install-pct {
  font-size: 12px;
  font-weight: 600;
  font-variant-numeric: tabular-nums;
  color: var(--primary, #2563eb);
  flex-shrink: 0;
}
.ext-install-spinner {
  width: 14px;
  height: 14px;
  border: 2px solid var(--border, #e2e8f0);
  border-top-color: var(--primary, #2563eb);
  border-radius: 50%;
  animation: ext-spin 0.8s linear infinite;
  flex-shrink: 0;
}
@keyframes ext-spin {
  to {
    transform: rotate(360deg);
  }
}
.ext-install-bar {
  position: relative;
  height: 7px;
  border-radius: 999px;
  background: rgba(100, 116, 139, 0.16);
  overflow: hidden;
  margin: 9px 0 7px;
}
.ext-install-fill {
  position: relative;
  height: 100%;
  border-radius: 999px;
  background: linear-gradient(90deg, #3b82f6, #22c1c3);
  transition: width 0.35s cubic-bezier(0.4, 0, 0.2, 1);
  overflow: hidden;
}
.ext-install-fill::after {
  content: '';
  position: absolute;
  inset: 0;
  background: linear-gradient(100deg, transparent 20%, rgba(255, 255, 255, 0.6) 50%, transparent 80%);
  transform: translateX(-100%);
  animation: ext-shine 1.3s ease-in-out infinite;
}
@keyframes ext-shine {
  to {
    transform: translateX(100%);
  }
}
.ext-install-bar.indeterminate::before {
  content: '';
  position: absolute;
  top: 0;
  bottom: 0;
  width: 35%;
  border-radius: 999px;
  background: linear-gradient(90deg, #3b82f6, #22c1c3);
  animation: ext-slide 1.1s cubic-bezier(0.4, 0, 0.2, 1) infinite;
}
@keyframes ext-slide {
  0% {
    left: -35%;
  }
  100% {
    left: 100%;
  }
}
.ext-install-detail {
  font-size: 12px;
  color: var(--text-2, #475569);
  font-variant-numeric: tabular-nums;
}

/* VC++ 运行库行内进度 */
.vc-row-progress {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
  font-variant-numeric: tabular-nums;
}
.vc-row-progress .spin {
  width: 12px;
  height: 12px;
  flex-shrink: 0;
}
.vc-row-detail {
  flex: 1;
  min-width: 0;
}
.vc-row-time {
  margin-left: auto;
  flex-shrink: 0;
}
</style>
