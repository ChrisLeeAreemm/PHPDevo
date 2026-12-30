<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from 'vue';
import { useRouter } from 'vue-router';
import Icon from '../components/Icon.vue';
import BrandIcon from '../components/BrandIcon.vue';
import ToggleSwitch from '../components/ToggleSwitch.vue';
import StatusBadge from '../components/StatusBadge.vue';
import VcredistPrompt from '../components/VcredistPrompt.vue';
import { useAppStore } from '../stores/app';
import { useServicesStore } from '../stores/services';
import { useSitesStore } from '../stores/sites';
import { useRuntimesStore } from '../stores/runtimes';
import { api } from '../api/ipc';
import {
  errText,
  formatBytes,
  phpFcgId,
  procKey,
  type CliPhpStatus,
  type EngineKind,
  type ProcId,
  type ServiceStatus,
  type SystemResources,
} from '../types/models';

interface KitRow {
  key: string;
  runtimeId: string;
  name: string;
  meta: string;
  status: ServiceStatus | null;
  installed: boolean;
  busy: boolean;
  startId?: ProcId;
  configRoute: string;
}

const app = useAppStore();
const services = useServicesStore();
const sites = useSitesStore();
const runtimes = useRuntimesStore();
const router = useRouter();

const engineBusy = ref(false);
const dbEngine = ref<'mysql' | 'mariadb'>('mysql');
const dbName = ref('');
const dbBusy = ref(false);

const resources = ref<SystemResources | null>(null);
const pmaBusy = ref(false);
const cliStatus = ref<CliPhpStatus | null>(null);
const cliBusy = ref(false);
let resTimer: number | null = null;

async function loadCli() {
  try {
    cliStatus.value = await api.cliPhpStatus();
  } catch {
    /* 读取失败时保留上次状态 */
  }
}

async function setCliVersion(version: string) {
  if (cliBusy.value) return;
  cliBusy.value = true;
  try {
    cliStatus.value = await api.cliPhpSet(version);
    const st = cliStatus.value;
    const ver = st.effective_display ?? st.effective ?? '';
    if (st.command_ready) {
      app.toast('success', '命令行 PHP 已切换', `终端 php → PHP ${ver}（已打开的终端需重新打开）`);
    } else if (st.shadowed_by) {
      app.toast('warn', '已切换，但命令行被其它 PHP 抢先', `PATH 中 ${st.shadowed_by} 排在前面，请以管理员身份运行 PHPDevo 后重试`);
    } else if (!st.path_enabled) {
      app.toast('warn', '已切换所选版本', '尚未启用全局 php 命令，终端中暂不生效');
    } else {
      app.toast('success', '已切换所选版本', 'PHP 转发脚本已更新');
    }
  } catch (e) {
    app.toast('error', '切换命令行 PHP 失败', errText(e));
  } finally {
    cliBusy.value = false;
  }
}

async function toggleCliPath() {
  if (!cliStatus.value || cliBusy.value) return;
  const enable = !cliStatus.value.path_enabled;
  cliBusy.value = true;
  try {
    cliStatus.value = await api.cliPhpPathSet(enable);
    const st = cliStatus.value;
    if (!enable) {
      app.toast('success', '已移除全局 php 命令', '系统与用户 PATH 中的 PHPDevo 条目已清理');
    } else if (st.command_ready) {
      app.toast('success', '已启用全局 php 命令', '新打开终端运行 php 即为所选版本（已打开的终端需重开）');
    } else if (st.shadowed_by) {
      app.toast('warn', '已启用，但命令行被其它 PHP 抢先', `PATH 中 ${st.shadowed_by} 排在前面，请以管理员身份运行 PHPDevo 后重试`);
    } else {
      app.toast('success', '已启用全局 php 命令');
    }
  } catch (e) {
    app.toast('error', '操作失败', errText(e));
  } finally {
    cliBusy.value = false;
  }
}

async function openCliTerminal(shell: 'cmd' | 'ps') {
  try {
    await api.cliOpenTerminal(shell);
  } catch (e) {
    app.toast('error', '打开终端失败', errText(e));
  }
}


async function loadResources() {
  try {
    resources.value = await api.systemResources();
  } catch {
    /* 读取失败时保留上一次数据 */
  }
}

onMounted(async () => {
  await Promise.all([
    services.refresh(),
    sites.refresh(),
    runtimes.refresh(),
    loadResources(),
    loadCli(),
  ]);
  resTimer = window.setInterval(loadResources, 3000);
});

onBeforeUnmount(() => {
  if (resTimer != null) window.clearInterval(resTimer);
});

function statusFor(id: ProcId, label: string, logId: string): ServiceStatus {
  return (
    services.byKey[procKey(id)] ?? {
      id,
      state: 'stopped',
      pid: null,
      exit_code: null,
      started_at: null,
      log_id: logId,
      label,
    }
  );
}

function runtimeInstalled(id: string): boolean {
  return runtimes.list.some((r) => r.id === id && r.installed);
}

function runtimeOf(id: string) {
  return (
    runtimes.list.find((r) => r.id === id && r.installed) ??
    runtimes.list.find((r) => r.id === id) ??
    null
  );
}

function phpPort(version: string): number {
  const [major, minor] = version.split('.').map((x) => Number(x) || 0);
  return 9000 + major * 10 + minor;
}

const engineKind = computed<EngineKind>(() => app.settings?.engine ?? 'nginx');
const engineRuntimeId = computed(() => (engineKind.value === 'apache' ? 'apache' : 'nginx'));
const engineLabel = computed(() => (engineKind.value === 'apache' ? 'Apache' : 'Nginx'));

const engineStatus = computed(() =>
  statusFor('engine', `${engineLabel.value}（Web 引擎）`, 'engine'),
);
const engineRunning = computed(() => engineStatus.value.state === 'running');

const engineRow = computed<KitRow>(() => {
  const rt = runtimeOf(engineRuntimeId.value);
  const installed = runtimeInstalled(engineRuntimeId.value);
  return {
    key: 'engine',
    runtimeId: engineRuntimeId.value,
    name: `${engineLabel.value}（Web 引擎）`,
    meta: installed
      ? `端口 ${app.settings?.engine_http_port ?? 80}${rt?.display_version ? ` · ${rt.display_version}` : ''}`
      : `${engineLabel.value} 未安装，请先在「运行时」安装`,
    status: engineStatus.value,
    installed,
    busy: engineBusy.value || !!services.busy.engine,
    startId: 'engine',
    configRoute: '/sites',
  };
});

const phpRows = computed<KitRow[]>(() => {
  const list = runtimes.list
    .filter((r) => r.id === 'php' && r.installed)
    .sort((a, b) => a.version.localeCompare(b.version, undefined, { numeric: true }));
  if (list.length === 0) {
    return [
      {
        key: 'php-none',
        runtimeId: 'php',
        name: 'PHP 服务',
        meta: '尚未安装任何 PHP 版本（可选 5.6 / 7.0–7.4 / 8.1–8.6）',
        status: null,
        installed: false,
        busy: false,
        configRoute: '/runtimes',
      },
    ];
  }
  return list.map((r) => {
    const id = phpFcgId(r.version);
    return {
      key: `php-${r.version}`,
      runtimeId: 'php',
      name: `PHP ${r.version}`,
      meta: `端口 ${phpPort(r.version)}${r.display_version && r.display_version !== r.version ? ` · ${r.display_version}` : ''}`,
      status: statusFor(id, `PHP ${r.version}`, `php_fcg.${r.version}`),
      installed: true,
      busy: !!services.busy[procKey(id)],
      startId: id,
      configRoute: '/runtimes',
    };
  });
});

const dbRows = computed<KitRow[]>(() => {
  const specs = [
    { id: 'mysql' as ProcId, name: 'MySQL', runtimeId: 'mysql', port: app.settings?.mysql_port ?? 3306 },
    { id: 'mariadb' as ProcId, name: 'MariaDB', runtimeId: 'mariadb', port: app.settings?.mariadb_port ?? 3307 },
    { id: 'redis' as ProcId, name: 'Redis', runtimeId: 'redis', port: app.settings?.redis_port ?? 6379 },
  ];
  return specs.map((d) => {
    const installed = runtimeInstalled(d.runtimeId);
    const rt = runtimeOf(d.runtimeId);
    return {
      key: d.runtimeId,
      runtimeId: d.runtimeId,
      name: d.name,
      meta: installed
        ? `端口 ${d.port}${rt?.display_version ? ` · ${rt.display_version}` : ''}`
        : `${d.name} 未安装，请先在「运行时」安装`,
      status: statusFor(d.id, d.name, d.runtimeId),
      installed,
      busy: !!services.busy[procKey(d.id)],
      startId: d.id,
      configRoute: '/settings',
    };
  });
});

const kitRows = computed<KitRow[]>(() => [engineRow.value, ...phpRows.value, ...dbRows.value]);

// 套件列表拖拽排序（顺序保存在本机）
const KIT_ORDER_KEY = 'phpdevo.kitOrder';
function loadKitOrder(): string[] {
  try {
    const raw = localStorage.getItem(KIT_ORDER_KEY);
    if (raw) {
      const arr = JSON.parse(raw);
      if (Array.isArray(arr)) return arr.filter((x): x is string => typeof x === 'string');
    }
  } catch {
    /* 忽略损坏的本地顺序 */
  }
  return [];
}
const kitOrder = ref<string[]>(loadKitOrder());
const displayKitRows = computed<KitRow[]>(() => {
  const order = kitOrder.value;
  return [...kitRows.value].sort((a, b) => {
    const ia = order.indexOf(a.key);
    const ib = order.indexOf(b.key);
    if (ia === -1 && ib === -1) return 0;
    if (ia === -1) return 1;
    if (ib === -1) return -1;
    return ia - ib;
  });
});
const dragKey = ref('');
const dragOverKey = ref('');

function onKitDragStart(key: string, e: DragEvent) {
  dragKey.value = key;
  dragOverKey.value = '';
  if (e.dataTransfer) {
    e.dataTransfer.effectAllowed = 'move';
    e.dataTransfer.setData('text/plain', key);
  }
}

function onKitDragOver(key: string, e: DragEvent) {
  if (!dragKey.value) return;
  e.preventDefault();
  if (e.dataTransfer) e.dataTransfer.dropEffect = 'move';
  if (dragOverKey.value !== key) dragOverKey.value = key;
}

function onKitDrop(key: string) {
  const src = dragKey.value;
  dragKey.value = '';
  dragOverKey.value = '';
  if (!src || src === key) return;
  const keys = displayKitRows.value.map((r) => r.key);
  const from = keys.indexOf(src);
  const to = keys.indexOf(key);
  if (from === -1 || to === -1) return;
  keys.splice(from, 1);
  keys.splice(to, 0, src);
  kitOrder.value = keys;
  try {
    localStorage.setItem(KIT_ORDER_KEY, JSON.stringify(keys));
  } catch {
    /* 无法保存时仍保留本次排序 */
  }
}

function onKitDragEnd() {
  dragKey.value = '';
  dragOverKey.value = '';
}

const runningCount = computed(() => services.list.filter((s) => s.state === 'running').length);
const installedPhpCount = computed(
  () => runtimes.list.filter((r) => r.id === 'php' && r.installed).length,
);
const totalPhpCount = computed(() => runtimes.list.filter((r) => r.id === 'php').length || 12);
const defaultSite = computed(() => sites.list.find((s) => s.id === 'default') ?? null);
const pmaRuntime = computed(() => runtimes.list.find((r) => r.id === 'phpmyadmin') ?? null);
const pmaInstalled = computed(() => !!pmaRuntime.value?.installed);
const pmaInstalling = computed(() => pmaBusy.value || !!pmaRuntime.value?.installing);

function pct(used: number, total: number): number {
  if (!total || total <= 0) return 0;
  return Math.max(0, Math.min(100, Math.round((used / total) * 100)));
}

async function openPhpMyAdmin() {
  await app.syncHosts();
  await sites.openUrl('__phpmyadmin');
}

async function installPhpMyAdmin() {
  if (pmaInstalling.value) return;
  pmaBusy.value = true;
  try {
    await api.runtimeInstall('phpmyadmin', null);
    app.toast('info', '开始下载 phpMyAdmin', '下载完成后可直接在此打开');
    await runtimes.refresh();
  } catch (e) {
    app.toast('error', '下载 phpMyAdmin 失败', errText(e));
  } finally {
    pmaBusy.value = false;
  }
}

async function switchEngine(kind: EngineKind) {
  if (engineKind.value === kind) return;
  engineBusy.value = true;
  try {
    const ok = await services.setEngine(kind);
    if (ok) await sites.refresh();
  } finally {
    engineBusy.value = false;
  }
}

const pendingRows = ref<Record<string, boolean>>({});
const pendingTick = ref(0);

function kitRowChecked(row: KitRow): boolean {
  // 读取 pendingTick 以建立响应式依赖
  void pendingTick.value;
  if (row.key in pendingRows.value) return pendingRows.value[row.key];
  return row.status?.state === 'running';
}

function kitRowLoading(row: KitRow): boolean {
  void pendingTick.value;
  return row.busy || row.key in pendingRows.value;
}

async function toggleRow(row: KitRow, on: boolean) {
  if (!row.startId || kitRowLoading(row)) return;
  pendingRows.value = { ...pendingRows.value, [row.key]: on };
  pendingTick.value++;
  try {
    if (on) await services.start(row.startId);
    else await services.stop(row.startId);
  } finally {
    const next = { ...pendingRows.value };
    delete next[row.key];
    pendingRows.value = next;
    pendingTick.value++;
  }
}

async function restartRow(row: KitRow) {
  if (!row.startId) return;
  await services.restart(row.startId);
}

async function createDb() {
  if (!dbName.value.trim()) {
    app.toast('warn', '请填写数据库名称');
    return;
  }
  dbBusy.value = true;
  try {
    await api.dbCreateDatabase(dbEngine.value, dbName.value.trim());
    app.toast('success', '数据库已创建', `${dbEngine.value} / ${dbName.value.trim()}`);
    dbName.value = '';
  } catch (e) {
    app.toast('error', '创建数据库失败', errText(e));
  } finally {
    dbBusy.value = false;
  }
}
</script>

<template>
  <div class="page">
    <!-- 前置检查 -->
    <div v-if="app.prereq && !app.prereq.os_ok" class="alert alert-error">
      <Icon name="warning" :size="16" />
      <div>当前系统不满足要求：需要 Windows 10 1809+ / Windows 11 x64（检测到 build {{ app.prereq.os_build }}）。</div>
    </div>
    <VcredistPrompt />
    <div v-if="app.recovery" class="alert alert-info">
      <Icon name="info" :size="16" />
      <div style="flex: 1">
        <strong>崩溃恢复提示（{{ app.recovery.detected_at }}）</strong>：{{ app.recovery.message }}
        <div class="tiny mono" style="margin-top: 4px">上次运行中的进程：{{ app.recovery.procs.join('、') }}</div>
      </div>
      <button class="btn btn-sm btn-ghost" @click="app.clearRecovery()">知道了</button>
    </div>

    <!-- 启动区：一键启动 + 命令行 PHP（左右布局，仪表盘式操作） -->
    <div class="dash-hero">
      <div id="sec-quick" class="card hero-card">
        <div class="card-title">
          <Icon name="dashboard" /> 一键启动
          <span class="spacer" />
          <span class="tiny muted">Web 引擎 · PHP · 数据库</span>
        </div>
        <div class="hero-main">
          <div class="hero-actions">
            <button class="btn btn-success quick-main" :disabled="app.globalBusy" @click="app.startAll()">
              <span v-if="app.globalBusy" class="spin" /><Icon v-else name="play" :size="14" /> 一键启动
            </button>
            <button class="btn quick-main" :disabled="app.globalBusy" @click="app.stopAll()">
              <Icon name="stop" :size="14" /> 一键停止
            </button>
          </div>
          <div class="hero-row">
            <span class="small muted">Web 引擎</span>
            <div class="seg">
              <button
                type="button"
                class="seg-btn"
                :class="{ active: engineKind === 'nginx' }"
                :disabled="engineBusy"
                :title="runtimeInstalled('nginx') ? '切换到 Nginx' : 'Nginx 未安装，请先在「运行时」安装'"
                @click="switchEngine('nginx')"
              >
                <Icon v-if="engineKind === 'nginx'" name="check" :size="12" /> Nginx
                <span v-if="!runtimeInstalled('nginx')" class="seg-note">未安装</span>
              </button>
              <button
                type="button"
                class="seg-btn"
                :class="{ active: engineKind === 'apache' }"
                :disabled="engineBusy"
                :title="runtimeInstalled('apache') ? '切换到 Apache' : 'Apache 未安装，请先在「运行时」安装'"
                @click="switchEngine('apache')"
              >
                <Icon v-if="engineKind === 'apache'" name="check" :size="12" /> Apache
                <span v-if="!runtimeInstalled('apache')" class="seg-note">未安装</span>
              </button>
            </div>
            <span v-if="engineBusy" class="spin" />
            <StatusBadge :state="engineRunning ? 'running' : engineStatus.state" />
          </div>
          <div class="hero-row">
            <button
              class="btn btn-sm"
              :disabled="!engineRunning || services.reloadingEngine"
              @click="services.reloadEngine()"
            >
              <span v-if="services.reloadingEngine" class="spin" />
              <Icon v-else name="refresh" :size="13" />
              {{ services.reloadingEngine ? '重载中…' : '重载配置' }}
            </button>
            <button
              v-if="defaultSite"
              class="btn btn-sm"
              :title="`打开默认站点 ${defaultSite.hosts[0] ?? ''}`"
              @click="sites.openUrl('default')"
            >
              <Icon name="external" :size="13" /> 默认站点
            </button>
            <button
              v-if="app.hostsPending > 0"
              class="btn btn-sm"
              title="将站点域名写入 hosts"
              @click="app.syncHosts()"
            >
              <Icon name="upload" :size="13" /> 同步 hosts（{{ app.hostsPending }}）
            </button>
          </div>
        </div>
      </div>

      <!-- 命令行 PHP -->
      <div id="sec-cli" class="card hero-card">
        <div class="card-title">
          <BrandIcon id="php" :size="18" /> 命令行 PHP
          <span class="spacer" />
          <span v-if="cliStatus?.command_ready" class="badge badge-green">
            终端 php → PHP {{ cliStatus.effective_display ?? cliStatus.effective }}
          </span>
          <span v-else-if="cliStatus?.path_enabled && cliStatus.installed.length > 0" class="badge badge-red">
            命令行 php 未指向所选版本
          </span>
          <span v-else-if="cliStatus && cliStatus.installed.length > 0" class="badge">
            全局 php 命令未启用
          </span>
        </div>
        <div v-if="!cliStatus" class="tiny muted">正在读取…</div>
        <div v-else-if="cliStatus.installed.length === 0" class="row-wrap">
          <span class="tiny muted">尚未安装 PHP，请先在「运行时」安装任意版本。</span>
          <button class="btn btn-sm" @click="router.push('/runtimes')">去安装</button>
        </div>
        <div v-else class="cli-quick">
          <div class="field">
            <label>终端使用的 PHP 版本</label>
            <select
              :value="cliStatus.selected"
              :disabled="cliBusy"
              @change="setCliVersion(($event.target as HTMLSelectElement).value)"
            >
              <option value="">自动（最高已安装版本）</option>
              <option v-for="v in cliStatus.installed" :key="v" :value="v">PHP {{ v }}</option>
            </select>
            <span class="hint">终端与第三方工具直接运行 php 时使用的版本。</span>
          </div>
          <div class="row-wrap cli-actions">
            <button
              class="btn btn-sm"
              :class="cliStatus.path_enabled ? '' : 'btn-primary'"
              :disabled="cliBusy"
              :title="cliStatus.path_enabled ? '点击移除全局 php 命令' : '点击启用全局 php 命令（写入系统 PATH 最前）'"
              @click="toggleCliPath"
            >
              <span v-if="cliBusy" class="spin" />
              {{ cliStatus.path_enabled ? '已启用全局 php 命令' : '启用全局 php 命令' }}
            </button>
            <button class="btn btn-sm" :disabled="cliBusy" title="打开命令提示符（PATH 已指向所选 PHP）" @click="openCliTerminal('cmd')">
              打开终端
            </button>
          </div>
          <div v-if="cliStatus.path_enabled && cliStatus.shadowed_by" class="alert alert-warn">
            <div class="cli-alert-body">
              <div>
                <b>命令行 PHP 切换未生效：</b>{{ cliStatus.shadowed_by
                }}<template v-if="cliStatus.resolved_display">（PHP {{ cliStatus.resolved_display }}）</template>
                在 PATH 中排在前面，终端仍会优先调用它。
              </div>
              <div class="tiny muted">
                PHPDevo 会自动把 {{ cliStatus.bin_dir }} 提到系统 PATH 最前；若持续出现，请以管理员身份重新打开 PHPDevo。
              </div>
            </div>
          </div>
          <div v-else-if="!cliStatus.path_enabled" class="tiny muted">
            <template v-if="cliStatus.resolved_php">终端当前命中的是 {{ cliStatus.resolved_php }}；</template>
            启用全局 php 命令后，新打开终端里的 php 将指向所选版本（已打开的终端需重新打开）。
          </div>
          <div v-else-if="cliStatus.command_ready" class="tiny muted">
            已打开的终端 / IDE 需重新打开后生效。
          </div>
        </div>
      </div>
    </div>

    <!-- 套件 -->
    <div id="sec-kit" class="card">
      <div class="card-title">
        <Icon name="runtimes" /> 套件
        <span class="spacer" />
        <span class="tiny muted">
          运行中 {{ runningCount }} · 站点 {{ sites.webSites.length }}（CLI {{ sites.cliSites.length }}）· PHP {{ installedPhpCount }}/{{ totalPhpCount }}
        </span>
      </div>
      <div class="kit-list">
        <div
          v-for="row in displayKitRows"
          :key="row.key"
          class="kit-row"
          :class="{ off: !row.installed, dragging: dragKey === row.key, 'drag-over': dragOverKey === row.key && dragKey !== row.key }"
          draggable="true"
          @dragstart="onKitDragStart(row.key, $event)"
          @dragover="onKitDragOver(row.key, $event)"
          @drop.prevent="onKitDrop(row.key)"
          @dragend="onKitDragEnd"
        >
          <span class="kit-drag-handle" title="拖拽排序">⋮⋮</span>
          <span
            class="kit-dot"
            :class="row.installed ? (row.status?.state === 'running' ? 'on' : 'off') : 'none'"
          />
          <div class="kit-main">
            <div class="kit-name">
              <BrandIcon :id="row.runtimeId" :size="15" />
              <span>{{ row.name }}</span>
            </div>
            <div class="kit-meta">{{ row.meta }}</div>
          </div>
          <StatusBadge :state="row.installed ? (row.status?.state ?? 'stopped') : 'not_installed'" />
          <div class="kit-actions">
            <template v-if="row.installed && row.startId">
              <ToggleSwitch
                :checked="kitRowChecked(row)"
                :loading="kitRowLoading(row)"
                :title="kitRowChecked(row) ? '点击停止' : '点击启动'"
                @change="toggleRow(row, $event)"
              />
              <button
                class="btn btn-sm"
                :disabled="row.busy || row.status?.state !== 'running'"
                @click="restartRow(row)"
              >
                <Icon name="refresh" :size="12" /> 重启
              </button>
              <button class="btn btn-sm" @click="router.push(row.configRoute)">
                <Icon name="settings" :size="12" /> 配置
              </button>
            </template>
            <button v-else class="btn btn-sm btn-primary" @click="router.push('/runtimes')">
              <Icon name="download" :size="12" /> 去安装
            </button>
          </div>
        </div>
      </div>
    </div>

    <!-- 快捷工具 -->
    <div id="sec-tools" class="grid grid-2">
      <div class="card">
        <div class="card-title">
          <BrandIcon id="phpmyadmin" :size="18" /> 数据库工具
          <span class="spacer" />
          <button v-if="pmaInstalled" class="btn btn-sm" @click="openPhpMyAdmin">
            <Icon name="external" :size="13" /> 打开 phpMyAdmin
          </button>
          <button
            v-else
            class="btn btn-sm btn-primary"
            :disabled="pmaInstalling"
            @click="installPhpMyAdmin"
          >
            <span v-if="pmaInstalling" class="spin" /><Icon v-else name="download" :size="13" />
            {{ pmaInstalling ? '下载中…' : '下载 phpMyAdmin' }}
          </button>
        </div>
        <div class="db-tool-row">
          <select v-model="dbEngine" class="input-sm db-engine">
            <option value="mysql">MySQL</option>
            <option value="mariadb">MariaDB</option>
          </select>
          <input
            v-model="dbName"
            type="text"
            class="input-sm db-name"
            placeholder="数据库名称"
            @keyup.enter="createDb"
          />
          <button class="btn btn-sm btn-primary db-create" :disabled="dbBusy" @click="createDb">
            <span v-if="dbBusy" class="spin" /><Icon v-else name="plus" :size="13" /> 创建数据库
          </button>
        </div>
        <div class="tiny muted db-hint">
          默认账号 root / {{ app.settings?.db_root_password ?? 'root' }}（可在设置中修改）
        </div>
      </div>
      <div class="card">
        <div class="card-title"><Icon name="sites" /> 快捷入口</div>
        <div class="row-wrap">
          <button class="btn btn-sm btn-primary" @click="router.push('/sites/new')">
            <Icon name="plus" :size="13" /> 新建站点
          </button>
          <button class="btn btn-sm" @click="router.push('/sites')">站点列表</button>
          <button class="btn btn-sm" @click="router.push('/projects')">
            <Icon name="projects" :size="13" /> CLI 项目
          </button>
          <button class="btn btn-sm" @click="router.push('/ports')">
            <Icon name="ports" :size="13" /> 端口诊断
          </button>
          <button class="btn btn-sm" @click="router.push('/logs')">
            <Icon name="logs" :size="13" /> 日志
          </button>
        </div>
        <div v-if="defaultSite" class="tiny muted" style="margin-top: 8px">
          默认站点：<span class="mono">{{ defaultSite.root }}</span>
          <span v-if="defaultSite.php_version"> · PHP {{ defaultSite.php_version }}</span>
        </div>
      </div>
    </div>

    <!-- 系统资源 -->
    <div id="sec-res" class="card">
      <div class="card-title">
        <Icon name="dashboard" /> 系统资源
        <span class="spacer" />
        <button class="btn btn-sm btn-ghost" title="刷新" @click="loadResources">
          <Icon name="refresh" :size="13" />
        </button>
      </div>
      <div v-if="!resources" class="tiny muted">正在读取系统信息…</div>
      <div v-else class="res-grid">
        <div class="res-item">
          <div class="res-head">
            <span class="res-label">CPU</span>
            <span class="res-value">{{ Math.round(resources.cpu_usage) }}%</span>
          </div>
          <div class="res-bar"><span :style="{ width: resources.cpu_usage + '%' }" /></div>
          <div class="tiny muted res-sub">{{ resources.cpu_name }}</div>
        </div>
        <div class="res-item">
          <div class="res-head">
            <span class="res-label">内存</span>
            <span class="res-value">
              {{ formatBytes(resources.memory_used) }} / {{ formatBytes(resources.memory_total) }}
              （{{ pct(resources.memory_used, resources.memory_total) }}%）
            </span>
          </div>
          <div class="res-bar">
            <span :style="{ width: pct(resources.memory_used, resources.memory_total) + '%' }" />
          </div>
          <div class="tiny muted res-sub">可用 {{ formatBytes(resources.memory_total - resources.memory_used) }}</div>
        </div>
        <div class="res-item">
          <div class="res-head">
            <span class="res-label">硬盘</span>
            <span class="res-value"></span>
          </div>
          <div v-if="resources.disks.length === 0" class="tiny muted res-sub">未检测到磁盘</div>
          <div v-for="d in resources.disks" :key="d.mount" class="disk-row">
            <span class="disk-name mono">{{ d.mount }}</span>
            <div class="res-bar"><span :style="{ width: pct(d.used, d.total) + '%' }" /></div>
            <span class="tiny muted disk-text">
              {{ formatBytes(d.used) }} / {{ formatBytes(d.total) }}（可用 {{ formatBytes(d.free) }}）
            </span>
          </div>
        </div>
        <div class="res-item">
          <div class="res-head">
            <span class="res-label">显卡</span>
            <span class="res-value"></span>
          </div>
          <div v-if="resources.gpus.length === 0" class="tiny muted res-sub">未检测到显卡信息</div>
          <div v-for="g in resources.gpus" :key="g" class="tiny res-gpu">{{ g }}</div>
        </div>
      </div>
    </div>
  </div>
</template>
