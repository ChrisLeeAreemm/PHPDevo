<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue';
import LogViewer from '../components/LogViewer.vue';
import Icon from '../components/Icon.vue';
import { api } from '../api/ipc';
import { useAppStore } from '../stores/app';
import { useSitesStore } from '../stores/sites';
import { useRuntimesStore } from '../stores/runtimes';
import { errText, formatBytes, type LogFile } from '../types/models';

const app = useAppStore();
const sites = useSitesStore();
const runtimes = useRuntimesStore();
const files = ref<LogFile[]>([]);
const selectedId = ref('');
const loading = ref(false);
const viewer = ref<InstanceType<typeof LogViewer> | null>(null);

type LogTabId = 'all' | 'web' | 'php' | 'db' | 'cli' | 'other';
const TABS: { id: LogTabId; label: string }[] = [
  { id: 'all', label: '全部' },
  { id: 'web', label: 'Web 引擎 / 站点' },
  { id: 'php', label: 'PHP' },
  { id: 'db', label: '数据库 / Redis' },
  { id: 'cli', label: 'CLI / Composer' },
  { id: 'other', label: '其他' },
];
const activeTab = ref<LogTabId>('all');
const activeScope = ref<string>('all');

const SCOPE_TITLES: Record<LogTabId, string> = {
  all: '',
  web: '按引擎 / 站点',
  php: '按版本',
  db: '按数据库类型',
  cli: '按项目',
  other: '按来源',
};

const FIXED_ORDER: Partial<Record<LogTabId, string[]>> = {
  web: ['engine:nginx', 'engine:apache'],
  db: ['db:mysql', 'db:mariadb', 'db:redis'],
  cli: ['cli:composer'],
};

interface Classified {
  tab: LogTabId;
  scope: string;
}

function classify(f: LogFile): Classified {
  const id = f.id;
  if (id.startsWith('nginx/') || id.startsWith('apache/')) {
    const engine = id.startsWith('nginx/') ? 'nginx' : 'apache';
    const name = id.slice(engine.length + 1).toLowerCase();
    if (name === 'access.log' || name === 'error.log') {
      return { tab: 'web', scope: `engine:${engine}` };
    }
    const m = name.match(/^(.+?)\.(access|error)\./);
    if (m) return { tab: 'web', scope: `site:${m[1]}` };
    return { tab: 'web', scope: `engine:${engine}` };
  }
  if (
    id === 'logs/engine.stdout.log' ||
    id === 'logs/engine.stderr.log' ||
    id === 'logs/nginx.out.log' ||
    id === 'logs/nginx.err.log'
  ) {
    const engine = id.includes('nginx') ? 'nginx' : (app.settings?.engine ?? 'nginx');
    return { tab: 'web', scope: `engine:${engine}` };
  }
  if (id.startsWith('logs/php_fcg.')) {
    const m = id.match(/^logs\/php_fcg\.(.+)\.(?:stdout|stderr)\.log$/);
    return { tab: 'php', scope: `php:${m?.[1] ?? 'unknown'}` };
  }
  if (id.startsWith('logs/mysql')) return { tab: 'db', scope: 'db:mysql' };
  if (id.startsWith('logs/mariadb')) return { tab: 'db', scope: 'db:mariadb' };
  if (id.startsWith('logs/redis')) return { tab: 'db', scope: 'db:redis' };
  if (id.startsWith('logs/composer.')) return { tab: 'cli', scope: 'cli:composer' };
  if (id.startsWith('logs/cli.')) {
    const m = id.match(/^logs\/cli\.(.+)\.(?:stdout|stderr)\.log$/);
    return { tab: 'cli', scope: `cli:${m?.[1] ?? 'unknown'}` };
  }
  const rest = id.replace(/^logs\//, '');
  const base = rest.split('/')[0].replace(/\.(stdout|stderr)\.log$/i, '');
  return { tab: 'other', scope: `other:${base || 'misc'}` };
}

function siteName(id: string): string {
  const wanted = id.toLowerCase();
  const found = sites.list.find((s) => s.id.toLowerCase() === wanted);
  if (found) return found.name;
  if (wanted.startsWith('__')) {
    // 内置站点 id（如 __phpmyadmin / __adminer）
    return wanted.slice(2);
  }
  return id;
}

function installedVersion(runtimeId: string): string {
  const found = runtimes.list.find((r) => r.id === runtimeId && r.installed);
  return found?.display_version ?? '';
}

function scopeLabel(tab: LogTabId, scope: string): string {
  if (scope.startsWith('engine:')) return scope.endsWith('apache') ? 'Apache 引擎' : 'Nginx 引擎';
  if (scope.startsWith('php:')) return `PHP ${scope.slice(4)}`;
  if (scope === 'db:mysql') {
    const v = installedVersion('mysql');
    return v ? `MySQL ${v}` : 'MySQL';
  }
  if (scope === 'db:mariadb') {
    const v = installedVersion('mariadb');
    return v ? `MariaDB ${v}` : 'MariaDB';
  }
  if (scope === 'db:redis') {
    const v = installedVersion('redis');
    return v ? `Redis ${v}` : 'Redis';
  }
  if (scope === 'cli:composer') return 'Composer';
  if (scope.startsWith('site:') || scope.startsWith('cli:')) {
    return scope.startsWith('site:') ? siteName(scope.slice(5)) : siteName(scope.slice(4));
  }
  if (scope.startsWith('other:')) return scope.slice(6) || '其他';
  return scope;
}

const tabCounts = computed<Record<LogTabId, number>>(() => {
  const counts: Record<LogTabId, number> = { all: files.value.length, web: 0, php: 0, db: 0, cli: 0, other: 0 };
  for (const f of files.value) counts[classify(f).tab] += 1;
  return counts;
});

interface ScopeChip {
  id: string;
  label: string;
  count: number;
}

const scopes = computed<ScopeChip[]>(() => {
  const tab = activeTab.value;
  if (tab === 'all') return [];
  const counts = new Map<string, number>();
  for (const f of files.value) {
    const c = classify(f);
    if (c.tab === tab) counts.set(c.scope, (counts.get(c.scope) ?? 0) + 1);
  }
  const fixed = FIXED_ORDER[tab] ?? [];
  const ids = [...counts.keys()];
  ids.sort((a, b) => {
    const oa = fixed.indexOf(a);
    const ob = fixed.indexOf(b);
    const ra = oa >= 0 ? oa : fixed.length;
    const rb = ob >= 0 ? ob : fixed.length;
    if (ra !== rb) return ra - rb;
    const la = scopeLabel(tab, a);
    const lb = scopeLabel(tab, b);
    if (tab === 'php') return parseFloat(a.slice(4)) - parseFloat(b.slice(4));
    return la.localeCompare(lb, 'zh-CN');
  });
  return ids.map((id) => ({ id, label: scopeLabel(tab, id), count: counts.get(id) ?? 0 }));
});

const filteredFiles = computed(() => {
  const tab = activeTab.value;
  const scope = activeScope.value;
  return files.value.filter((f) => {
    const c = classify(f);
    if (tab !== 'all' && c.tab !== tab) return false;
    if (tab !== 'all' && scope !== 'all' && c.scope !== scope) return false;
    return true;
  });
});

const selected = computed(() => files.value.find((f) => f.id === selectedId.value) ?? null);

function ensureSelection() {
  const list = filteredFiles.value;
  if (!list.some((f) => f.id === selectedId.value)) {
    selectedId.value = list[0]?.id ?? '';
  }
}

function pickTab(id: LogTabId) {
  activeTab.value = id;
  activeScope.value = 'all';
  ensureSelection();
  viewer.value?.reload();
}

function pickScope(id: string) {
  activeScope.value = id;
  ensureSelection();
  viewer.value?.reload();
}

watch(
  () => scopes.value.map((s) => s.id),
  (ids) => {
    if (activeScope.value !== 'all' && !ids.includes(activeScope.value)) {
      activeScope.value = 'all';
      ensureSelection();
    }
  },
);

async function load() {
  loading.value = true;
  try {
    files.value = await api.logList();
    ensureSelection();
  } catch (e) {
    app.toast('error', '读取日志列表失败', errText(e));
  } finally {
    loading.value = false;
  }
}

onMounted(async () => {
  await load();
  void sites.refresh();
  void runtimes.refresh();
});

function pick(f: LogFile) {
  selectedId.value = f.id;
}

async function afterClear() {
  await load();
  viewer.value?.reload();
}

async function reveal(path: string) {
  try {
    await api.appRevealPath(path);
  } catch (e) {
    app.toast('error', '无法在资源管理器中显示', errText(e));
  }
}
</script>

<template>
  <div class="page">
    <div class="page-head">
      <span class="spacer" />
      <button class="btn" :disabled="loading" @click="load"><Icon name="refresh" :size="14" /> 刷新列表</button>
    </div>

    <!-- 软件分类选项卡：按服务筛选日志，避免一次列出全部文件 -->
    <div class="tabs log-tabs" role="tablist">
      <button
        v-for="t in TABS"
        :key="t.id"
        type="button"
        role="tab"
        class="tab"
        :class="{ active: activeTab === t.id }"
        :aria-selected="activeTab === t.id"
        @click="pickTab(t.id)"
      >
        {{ t.label }}
        <span class="log-tab-count">{{ tabCounts[t.id] }}</span>
      </button>
    </div>

    <!-- 细分类：引擎 / 站点、PHP 版本、数据库类型、CLI 项目、其他来源 -->
    <div v-if="activeTab !== 'all' && (scopes.length > 0 || activeScope !== 'all')" class="log-scopes">
      <span class="log-scope-label">{{ SCOPE_TITLES[activeTab] }}</span>
      <button
        type="button"
        class="log-chip"
        :class="{ active: activeScope === 'all' }"
        @click="pickScope('all')"
      >
        全部
        <span class="log-chip-count">{{ tabCounts[activeTab] }}</span>
      </button>
      <button
        v-for="s in scopes"
        :key="s.id"
        type="button"
        class="log-chip"
        :class="{ active: activeScope === s.id }"
        :title="s.label"
        @click="pickScope(s.id)"
      >
        {{ s.label }}
        <span class="log-chip-count">{{ s.count }}</span>
      </button>
    </div>

    <div class="log-layout">
      <div class="card" style="display: flex; flex-direction: column; gap: 8px; min-width: 0">
        <div class="card-title" style="margin-bottom: 2px">
          日志文件（{{ filteredFiles.length }}<template v-if="filteredFiles.length !== files.length"> / {{ files.length }}</template>）
        </div>
        <div class="log-list">
          <div
            v-for="f in filteredFiles"
            :key="f.id"
            class="log-item"
            :class="{ active: f.id === selectedId }"
            @click="pick(f)"
          >
            <span class="log-name">{{ f.id }}</span>
            <span class="tiny muted">{{ formatBytes(f.size) }}<template v-if="f.modified_at"> · {{ f.modified_at }}</template></span>
            <span class="tiny link-path mono" title="在文件资源管理器中显示" @click.stop="reveal(f.path)">{{ f.path }}</span>
          </div>
          <div v-if="filteredFiles.length === 0" class="empty">
            <template v-if="loading"><span class="spin" /> 加载中…</template>
            <template v-else-if="files.length === 0">暂无日志文件。启动任意服务后会生成 &lt;proc-id&gt;.stdout.log / .stderr.log。</template>
            <template v-else>当前分类暂无日志文件。</template>
          </div>
        </div>
      </div>
      <LogViewer ref="viewer" :file="selected" @cleared="afterClear" />
    </div>
  </div>
</template>
