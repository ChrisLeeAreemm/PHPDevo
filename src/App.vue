<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, watch } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import Icon from './components/Icon.vue';
import PageNav from './components/PageNav.vue';
import { pageNavFor } from './pageNav';
import { useAppStore } from './stores/app';
import { useBackupStore } from './stores/backup';
import { useMigrateStore } from './stores/migrate';
import { useServicesStore } from './stores/services';
import { useSitesStore } from './stores/sites';
import { useRuntimesStore } from './stores/runtimes';
import { useScaffoldStore } from './stores/scaffold';
import { useUpdateStore } from './stores/update';
import {
  onAppNotice,
  onBackupProgress,
  onDownloadProgress,
  onEngineChanged,
  onMigrateDbProgress,
  onRuntimeError,
  onRuntimeInstalled,
  onScaffoldOutput,
  onScaffoldProgress,
  onServiceStatus,
} from './api/events';
import type { UnlistenFn } from '@tauri-apps/api/event';
import { formatBytes, procKey, RUNTIME_LABELS } from './types/models';
import { vcredistStage } from './utils/vcredist';

const route = useRoute();
const router = useRouter();
const app = useAppStore();
const backup = useBackupStore();
const services = useServicesStore();
const sites = useSitesStore();
const runtimes = useRuntimesStore();
const scaffold = useScaffoldStore();
const migrate = useMigrateStore();
const update = useUpdateStore();

const nav = [
  { to: '/', icon: 'dashboard', label: '概览' },
  { to: '/sites', icon: 'sites', label: '站点' },
  { to: '/create', icon: 'wand', label: '创建项目' },
  { to: '/projects', icon: 'projects', label: 'CLI 项目' },
  { to: '/runtimes', icon: 'runtimes', label: '运行时' },
  { to: '/composer', icon: 'terminal', label: 'Composer' },
  { to: '/migrate', icon: 'migrate', label: '迁移' },
  { to: '/backup', icon: 'backup', label: '备份恢复' },
  { to: '/ports', icon: 'ports', label: '端口' },
  { to: '/logs', icon: 'logs', label: '日志' },
  { to: '/settings', icon: 'settings', label: '设置' },
];

// 路由切换刷新 hosts 待同步数量：站点/迁移等操作后角标即时准确，无需先点开设置页
watch(
  () => route.fullPath,
  () => {
    void app.refreshHosts();
  },
);

const title = computed(() => (route.meta.title as string) || 'PHPDevo');
const pageNav = computed(() => pageNavFor(route.path));

// ---- 全局任务进度（跨页面可见：迁移 / 运行时安装与取消 / 扩展安装 / 卸载 / 本地导入）----

interface Activity {
  id: string;
  kind: 'migrate' | 'runtime' | 'ext' | 'uninstall' | 'import' | 'backup' | 'scaffold';
  title: string;
  detail: string;
  percent: number | null;
  elapsed: number | null;
  to: string;
  link: string;
}

const runtimesBusy = computed(
  () =>
    runtimes.list.some((r) => r.installing) ||
    !!runtimes.vcredistSetup ||
    Object.keys(runtimes.extTasks).length > 0 ||
    Object.keys(runtimes.uninstalling).length > 0 ||
    Object.keys(runtimes.importing).length > 0,
);

function isNavBusy(to: string): boolean {
  if (to === '/migrate') return migrate.importing;
  if (to === '/backup') return backup.busy;
  if (to === '/create') return scaffold.creating;
  if (to === '/runtimes') return runtimesBusy.value;
  return false;
}

const activities = computed<Activity[]>(() => {
  const out: Activity[] = [];
  const inPage = (p: string) => route.path.startsWith(p);
  if (inPage('/create')) {
    // 创建项目页内有完整阶段与日志，不重复显示胶囊
  } else if (scaffold.creating) {
    out.push({
      id: 'scaffold',
      kind: 'scaffold',
      title: `正在创建 ${scaffold.selectedSpec?.name ?? ''} 项目`.trim(),
      detail: scaffold.progressMessage || '准备中…',
      percent: scaffold.progressPercent,
      elapsed: scaffold.elapsed,
      to: '/create',
      link: '查看创建进度',
    });
  }
  // 备份 / 恢复：在备份页时已有完整进度卡片，其他页面通过悬浮胶囊展示
  if (backup.busy && !inPage('/backup')) {
    out.push({
      id: 'backup',
      kind: 'backup',
      title: backup.title,
      detail: backup.message,
      percent: backup.percent,
      elapsed: backup.elapsed,
      to: '/backup',
      link: '查看备份进度',
    });
  }
  // 迁移：在迁移页时已有完整进度卡片，其他页面通过悬浮胶囊展示
  if (migrate.importing && !inPage('/migrate')) {
    out.push({
      id: 'migrate',
      kind: 'migrate',
      title: migrate.progressTitle,
      detail: migrate.progressMessage,
      percent: migrate.dbProg ? migrate.dbPercent : null,
      elapsed: migrate.elapsed,
      to: '/migrate',
      link: '查看迁移进度',
    });
  }
  // VC++ 运行库自动安装：概览页与运行时页有内联进度，其余页面用悬浮胶囊展示
  if (runtimes.vcredistSetup && route.path !== '/' && !inPage('/runtimes')) {
    const st = vcredistStage(runtimes.progress['vcredist'] ?? null);
    out.push({
      id: 'vcredist-setup',
      kind: 'runtime',
      title: '正在安装 VC++ 运行库',
      detail: st.detail ? `${st.label} · ${st.detail}` : st.label,
      percent: st.percent,
      elapsed: runtimes.vcredistSetup.elapsed,
      to: '/runtimes',
      link: '查看运行时',
    });
  }
  if (!inPage('/runtimes')) {
    for (const r of runtimes.list) {
      if (!r.installing) continue;
      const p = runtimes.progress[r.id];
      let detail = '准备下载…';
      let percent: number | null = null;
      if (p) {
        if (p.phase === 'download') {
          if (p.total && p.total > 0) {
            percent = Math.min(100, Math.round((p.received / p.total) * 100));
            detail = `${formatBytes(p.received)} / ${formatBytes(p.total)}`;
          } else {
            detail = p.received > 0 ? `已下载 ${formatBytes(p.received)}` : '正在连接下载源…';
          }
        } else if (p.phase === 'verify') detail = '校验文件完整性…';
        else if (p.phase === 'extract') detail = '解压并安装…';
        else detail = p.phase;
      }
      out.push({
        id: `rt:${r.id}:${r.version}`,
        kind: 'runtime',
        title: `正在安装 ${RUNTIME_LABELS[r.id] ?? r.id} ${r.version}`,
        detail,
        percent,
        elapsed: null,
        to: '/runtimes',
        link: '查看运行时',
      });
    }
    for (const [key, label] of Object.entries(runtimes.uninstalling)) {
      out.push({
        id: `un:${key}`,
        kind: 'uninstall',
        title: `正在卸载 ${label}`,
        detail: '删除运行时文件与安装记录…',
        percent: null,
        elapsed: null,
        to: '/runtimes',
        link: '查看运行时',
      });
    }
    for (const [id, label] of Object.entries(runtimes.importing)) {
      out.push({
        id: `imp:${id}`,
        kind: 'import',
        title: `正在导入 ${label}`,
        detail: '解压并校验本地文件…',
        percent: null,
        elapsed: null,
        to: '/runtimes',
        link: '查看运行时',
      });
    }
  }
  // 扩展安装：进度面板只在扩展弹窗内，离开运行时页后也始终显示悬浮进度
  for (const t of Object.values(runtimes.extTasks)) {
    const p = runtimes.progress[`ext:${t.version}:${t.name}`];
    let detail = '正在准备…';
    let percent: number | null = null;
    if (p?.phase === 'resolve') detail = '正在匹配当前 PHP 版本的官方构建…';
    else if (p?.phase === 'download') {
      if (p.total && p.total > 0) {
        percent = Math.min(100, Math.round((p.received / p.total) * 100));
        detail = `${formatBytes(p.received)} / ${formatBytes(p.total)}`;
      } else {
        detail = p.received > 0 ? `已下载 ${formatBytes(p.received)}` : '正在连接下载源…';
      }
    } else if (p?.phase === 'extract') detail = '解压并放置扩展 DLL…';
    else if (p?.phase === 'enable') detail = '写入 php.ini 并重启 PHP 池…';
    out.push({
      id: `ext:${t.version}:${t.name}`,
      kind: 'ext',
      title: `正在安装扩展 ${t.title}`,
      detail,
      percent,
      elapsed: null,
      to: '/runtimes',
      link: '查看扩展',
    });
  }
  return out;
});

function goTask(to: string) {
  if (route.path !== to) void router.push(to);
}
const engineStatus = computed(() => services.byKey['engine']);
const engineRunning = computed(() => engineStatus.value?.state === 'running');
const engineLabel = computed(() => (app.settings?.engine === 'apache' ? 'Apache' : 'Nginx'));

let unlisteners: UnlistenFn[] = [];
let booted = false;

let updateTimer: number | null = null;

async function boot() {
  if (booted) return;
  booted = true;
  await app.init();
  await Promise.all([services.refresh(), sites.refresh(), runtimes.refresh()]);
  // 启动后静默检查更新（不打扰用户；网络不可达时忽略）
  updateTimer = window.setTimeout(() => {
    void update.checkUpdate(true);
  }, 3000);
}

function openUpdate() {
  void router.push('/settings').then(() => {
    window.setTimeout(() => {
      document.getElementById('sec-update')?.scrollIntoView({ behavior: 'smooth', block: 'start' });
    }, 120);
  });
}

onMounted(async () => {
  // 先注册事件再加载数据，避免漏事件
  try {
    unlisteners = await Promise.all([
      onServiceStatus((s) => {
        const prev = services.byKey[procKey(s.id)];
        services.handleEvent(s);
        if (s.state === 'exited' && prev && prev.state === 'running') {
          app.toast(
            'error',
            `${s.label} 意外退出`,
            `退出码 ${s.exit_code ?? '未知'}，请查看「日志」中的 ${s.log_id}.stderr.log`,
          );
        }
        if (s.id === 'engine' || typeof s.id === 'object') {
          // 引擎/CLI 状态变化后同步刷新一次，保证列表与后端一致
          services.refresh();
        }
      }),
      onDownloadProgress((p) => runtimes.handleProgress(p)),
      onRuntimeInstalled((r) => {
        runtimes.handleInstalled(r);
        if (r.id === 'phpmyadmin') sites.refresh();
      }),
      onRuntimeError((e) => runtimes.handleError(e)),
      onEngineChanged(async (kind) => {
        if (app.settings) app.settings.engine = kind;
        await services.refresh();
        await sites.refresh();
      }),
      onAppNotice((n) => app.pushNotice(n)),
      onMigrateDbProgress((p) => migrate.handleDbProgress(p)),
      onBackupProgress((p) => backup.handleProgress(p)),
      onScaffoldProgress((p) => scaffold.handleProgress(p)),
      onScaffoldOutput((o) => scaffold.handleOutput(o)),
    ]);
  } catch {
    /* 纯浏览器预览环境无 Tauri 事件 */
  }
  await boot();
});

onBeforeUnmount(() => {
  for (const u of unlisteners) u();
  unlisteners = [];
  if (updateTimer != null) window.clearTimeout(updateTimer);
});
</script>

<template>
  <div class="app-shell">
    <aside class="sidebar">
      <div class="brand">
        <div class="brand-logo">P</div>
        <div>
          <div class="brand-name">PHPDevo</div>
          <div class="brand-ver">v{{ app.info?.version ?? '0.1.0' }}</div>
        </div>
      </div>
      <nav class="nav">
        <router-link
          v-for="n in nav"
          :key="n.to"
          :to="n.to"
          class="nav-item"
          :class="{ active: n.to === '/' ? route.path === '/' : route.path.startsWith(n.to) }"
        >
          <span class="nav-icon"><Icon :name="n.icon" /></span>
          <span class="nav-label">{{ n.label }}</span>
          <span v-if="isNavBusy(n.to)" class="nav-spin" title="任务进行中" />
          <span v-if="n.to === '/settings' && app.hostsPending > 0" class="nav-badge" title="有 hosts 待同步条目">
            {{ app.hostsPending }}
          </span>
        </router-link>
      </nav>
      <div class="sidebar-foot">
        <div class="row" style="gap: 6px">
          <span class="badge" :class="engineRunning ? 'badge-green' : ''">
            <span v-if="engineRunning" class="dot" />
            {{ engineLabel }} {{ engineRunning ? '运行中' : '未运行' }}
          </span>
        </div>
        <div v-if="app.info" class="break" :title="app.info.paths.root">
          数据目录：{{ app.info.paths.root }}
        </div>
      </div>
    </aside>

    <div class="main">
      <header class="topbar">
        <div class="topbar-title">{{ title }}</div>
        <div class="topbar-spacer" />
        <div class="topbar-actions">
          <button
            v-if="update.info"
            class="btn btn-sm topbar-update"
            :title="`发现新版本 v${update.info.version}，前往设置更新`"
            @click="openUpdate"
          >
            <Icon name="download" :size="14" /> 新版本 v{{ update.info.version }}
          </button>
          <button
            v-if="app.hostsPending > 0"
            class="btn btn-sm"
            title="将站点域名写入 hosts"
            @click="app.syncHosts()"
          >
            <Icon name="upload" :size="14" /> 同步 hosts（{{ app.hostsPending }}）
          </button>
        </div>
      </header>
      <div class="content-row">
        <PageNav v-if="pageNav.length" :items="pageNav" :nav-key="route.fullPath" />
        <main class="content">
          <router-view v-if="app.ready" />
          <div v-else class="empty"><span class="spin" /> 正在加载…</div>
        </main>
      </div>
    </div>

    <TransitionGroup name="toast-list" tag="div" class="toasts">
      <div v-for="t in app.toasts" :key="t.id" class="toast" :class="t.level">
        <div style="flex: 1">
          <div class="toast-title">{{ t.title }}</div>
          <div v-if="t.message" class="toast-msg">{{ t.message }}</div>
        </div>
        <button class="toast-close" @click="app.dismissToast(t.id)">×</button>
      </div>
    </TransitionGroup>

    <!-- 全局任务进度（跨页面）：点击跳转到对应页面查看完整进度 -->
    <TransitionGroup name="task-fade" tag="div" class="task-dock">
      <div
        v-for="t in activities"
        :key="t.id"
        class="task-pill"
        :class="`task-${t.kind}`"
        role="button"
        tabindex="0"
        :title="`${t.title} · 点击查看`"
        @click="goTask(t.to)"
        @keyup.enter="goTask(t.to)"
      >
        <div class="task-pill-head">
          <span class="task-pill-spin" aria-hidden="true" />
          <span class="task-pill-title">{{ t.title }}</span>
          <span v-if="t.elapsed != null" class="task-pill-time">{{ t.elapsed }}s</span>
        </div>
        <div class="task-pill-bar" :class="{ indeterminate: t.percent == null }">
          <div v-if="t.percent != null" class="task-pill-fill" :style="{ width: t.percent + '%' }" />
        </div>
        <div class="task-pill-foot">
          <span class="task-pill-msg">{{ t.detail }}</span>
          <span class="task-pill-link">{{ t.link }} →</span>
        </div>
      </div>
    </TransitionGroup>
  </div>
</template>
