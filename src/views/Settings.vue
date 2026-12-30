<script setup lang="ts">
import { computed, onMounted, reactive, ref, watch } from 'vue';
import Icon from '../components/Icon.vue';
import BrandIcon from '../components/BrandIcon.vue';
import StatusBadge from '../components/StatusBadge.vue';
import { api } from '../api/ipc';
import { AUTOSTART_PRESETS, PORT_PRESETS, SPAWNER_PRESETS } from '../presets';
import { setThemeMode, themeMode } from '../composables/theme';
import { useAppStore } from '../stores/app';
import { useUpdateStore } from '../stores/update';
import { useServicesStore } from '../stores/services';
import { confirmAction } from '../utils/confirm';
import {
  errText,
  formatBytes,
  type CaStatus,
  type HostsStatus,
  type SettingsPatch,
  type StorageInfo,
  type SystemService,
} from '../types/models';

const app = useAppStore();
const update = useUpdateStore();
const services = useServicesStore();

const form = reactive({
  engine_http_port: 80,
  engine_https_port: 443,
  mysql_port: 3306,
  mariadb_port: 3307,
  redis_port: 6379,
  php_fcgi_children: '4+16',
  db_root_password: 'root',
  hosts_auto_sync: true,
  close_to_tray: true,
  auto_start: { mysql: true, mariadb: true, redis: true, cli_projects: true },
  iniOverrides: [] as { key: string; value: string }[],
  composer_mirror: 'auto',
});

const saving = ref(false);
const hosts = ref<HostsStatus | null>(null);
const hostsBusy = ref(false);
const autostart = ref(false);
const autostartSaved = ref(false);
const ca = ref<CaStatus | null>(null);
const caBusy = ref(false);
const hostsDiffCount = computed(() => {
  const h = hosts.value;
  return h ? h.pending_entries.length + (h.obsolete_entries?.length ?? 0) : 0;
});
const hostsBadge = computed<{ text: string; cls: string }>(() => {
  const h = hosts.value;
  if (!h) return { text: 'hosts 状态未知', cls: '' };
  if (h.locked_by && h.locked_by.length > 0) {
    return { text: `hosts 被占用：${h.locked_by.join('、')}`, cls: 'badge-amber' };
  }
  if (!h.elevated) return { text: '未以管理员运行', cls: 'badge-amber' };
  return h.writable
    ? { text: 'hosts 可写（管理员）', cls: 'badge-green' }
    : { text: 'hosts 不可写', cls: 'badge-amber' };
});
const sysServices = ref<SystemService[]>([]);
const sysBusy = ref<Record<string, boolean>>({});
const storage = ref<StorageInfo | null>(null);

async function loadStorageInfo() {
  try {
    storage.value = await api.appStorageInfo();
  } catch {
    /* 读取失败时保留上次结果 */
  }
}

// ---- 存储与缓存 ----
const cacheClearing = ref(false);
async function clearDownloadCache() {
  if (cacheClearing.value) return;
  const ok = await confirmAction(
    '将清理已下载的安装包缓存，不会影响已安装的运行时、站点与数据库；下次安装或重装时会重新下载。',
    { title: '清理下载缓存', okLabel: '立即清理' },
  );
  if (!ok) return;
  cacheClearing.value = true;
  try {
    const freed = await api.appClearCache();
    app.toast(
      'success',
      '下载缓存已清理',
      freed > 0 ? `已释放 ${formatBytes(freed)} 磁盘空间` : '没有可清理的缓存文件',
    );
    await loadStorageInfo();
  } catch (e) {
    app.toast('error', '清理失败', errText(e));
  } finally {
    cacheClearing.value = false;
  }
}

// ---- 预设档位（标准端口 / 仅 Web / 全部自启 等；自定义为 custom） ----
const portPreset = ref<string>('custom');
const autoStartPreset = ref<string>('custom');
const spawnerPreset = ref<string>('custom');

function detectPortPreset(): string {
  const p = PORT_PRESETS.find(
    (x) =>
      x.ports.engine_http_port === form.engine_http_port &&
      x.ports.engine_https_port === form.engine_https_port &&
      x.ports.mysql_port === form.mysql_port &&
      x.ports.mariadb_port === form.mariadb_port &&
      x.ports.redis_port === form.redis_port,
  );
  return p ? p.id : 'custom';
}
function applyPortPreset(id: string) {
  portPreset.value = id;
  const p = PORT_PRESETS.find((x) => x.id === id);
  if (p) Object.assign(form, p.ports);
}
function onPortPresetChange(e: Event) {
  applyPortPreset((e.target as HTMLSelectElement).value);
}

function detectAutoStartPreset(): string {
  const p = AUTOSTART_PRESETS.find(
    (x) =>
      x.value.mysql === form.auto_start.mysql &&
      x.value.mariadb === form.auto_start.mariadb &&
      x.value.redis === form.auto_start.redis &&
      x.value.cli_projects === form.auto_start.cli_projects,
  );
  return p ? p.id : 'custom';
}
function applyAutoStartPreset(id: string) {
  autoStartPreset.value = id;
  const p = AUTOSTART_PRESETS.find((x) => x.id === id);
  if (p) form.auto_start = { ...p.value };
}
function onAutoStartPresetChange(e: Event) {
  applyAutoStartPreset((e.target as HTMLSelectElement).value);
}

function detectSpawnerPreset(): string {
  const p = SPAWNER_PRESETS.find((x) => x.value === form.php_fcgi_children.trim());
  return p ? p.id : 'custom';
}
function applySpawnerPreset(id: string) {
  spawnerPreset.value = id;
  const p = SPAWNER_PRESETS.find((x) => x.id === id);
  if (p) form.php_fcgi_children = p.value;
}
function onSpawnerPresetChange(e: Event) {
  applySpawnerPreset((e.target as HTMLSelectElement).value);
}

const currentAutoStartText = computed(() => {
  const on: string[] = [];
  if (form.auto_start.mysql) on.push('MySQL');
  if (form.auto_start.mariadb) on.push('MariaDB');
  if (form.auto_start.redis) on.push('Redis');
  if (form.auto_start.cli_projects) on.push('CLI 项目');
  return on.length ? on.join('、') : '无（仅 Web 引擎与 PHP 池）';
});
const autoStartPresetHint = computed(() => `当前自启：${currentAutoStartText.value}`);

function loadFromSettings() {
  const s = app.settings;
  if (!s) return;
  form.engine_http_port = s.engine_http_port;
  form.engine_https_port = s.engine_https_port;
  form.mysql_port = s.mysql_port;
  form.mariadb_port = s.mariadb_port;
  form.redis_port = s.redis_port;
  form.php_fcgi_children = s.php_fcgi_children;
  form.db_root_password = s.db_root_password;
  form.hosts_auto_sync = s.hosts_auto_sync;
  form.close_to_tray = s.close_to_tray ?? true;
  form.composer_mirror = s.composer_mirror || 'auto';
  form.auto_start = { ...s.auto_start };
  form.iniOverrides = Object.entries(s.php_ini_overrides ?? {}).map(([key, value]) => ({ key, value }));
  portPreset.value = detectPortPreset();
  autoStartPreset.value = detectAutoStartPreset();
  spawnerPreset.value = detectSpawnerPreset();
}

watch(() => app.settings, loadFromSettings, { immediate: true, deep: true });

onMounted(async () => {
  await Promise.all([refreshHosts(), refreshSysServices(), loadStorageInfo(), refreshCa()]);
  try {
    autostart.value = await api.appAutostartGet();
    autostartSaved.value = autostart.value;
  } catch {
    /* 读取失败时保持未开启显示 */
  }
});

// ---- 本地 HTTPS 根证书 ----
async function refreshCa() {
  try {
    ca.value = await api.sslCaStatus();
  } catch {
    /* 读取失败时保留上次结果 */
  }
}

async function trustCa() {
  if (caBusy.value) return;
  caBusy.value = true;
  try {
    ca.value = await api.sslCaTrust();
    app.toast('success', '根证书已安装并信任', '启用 HTTPS 的站点已重新签发证书，刷新页面后生效');
  } catch (e) {
    app.toast('error', '安装根证书失败', errText(e));
  } finally {
    caBusy.value = false;
    await refreshCa();
  }
}

async function untrustCa() {
  if (caBusy.value) return;
  const ok = await confirmAction('取消信任后，浏览器访问 HTTPS 站点会再次提示证书无效。', {
    title: '取消信任根证书',
    okLabel: '取消信任',
    cancelLabel: '保留',
  });
  if (!ok) return;
  caBusy.value = true;
  try {
    ca.value = await api.sslCaUntrust();
    app.toast('success', '已取消信任根证书');
  } catch (e) {
    app.toast('error', '取消信任失败', errText(e));
  } finally {
    caBusy.value = false;
    await refreshCa();
  }
}

function pickTheme(mode: 'system' | 'light' | 'dark') {
  setThemeMode(mode);
}

const PROJECT_URL = 'https://github.com/ChrisLeeAreemm/PHPDevo';
async function openProjectUrl() {
  try {
    await api.appOpenUrl(PROJECT_URL);
  } catch (e) {
    app.toast('error', '打开链接失败', errText(e));
  }
}

async function save() {
  saving.value = true;
  try {
    const overrides: Record<string, string> = {};
    for (const row of form.iniOverrides) {
      const k = row.key.trim();
      if (k) overrides[k] = row.value;
    }
    const patch: SettingsPatch = {
      engine_http_port: Number(form.engine_http_port),
      engine_https_port: Number(form.engine_https_port),
      mysql_port: Number(form.mysql_port),
      mariadb_port: Number(form.mariadb_port),
      redis_port: Number(form.redis_port),
      php_fcgi_children: form.php_fcgi_children.trim(),
      db_root_password: form.db_root_password,
      hosts_auto_sync: form.hosts_auto_sync,
      close_to_tray: form.close_to_tray,
      composer_mirror: form.composer_mirror,
      auto_start: { ...form.auto_start },
      php_ini_overrides: overrides,
    };
    const ok = await app.saveSettings(patch);
    if (ok) {
      await refreshHosts();
      if (autostart.value !== autostartSaved.value) {
        try {
          const saved = await api.appAutostartSet(autostart.value);
          autostart.value = saved;
          autostartSaved.value = saved;
          app.toast(
            'success',
            saved ? '已开启开机自动启动' : '已关闭开机自动启动',
            saved ? '登录 Windows 后将自动在托盘启动 PHPDevo' : '',
          );
        } catch (e) {
          autostart.value = autostartSaved.value;
          app.toast('error', '开机自启设置失败', errText(e));
        }
      }
    }
  } finally {
    saving.value = false;
  }
}

function addOverride() {
  form.iniOverrides.push({ key: '', value: '' });
}
function removeOverride(i: number) {
  form.iniOverrides.splice(i, 1);
}

async function refreshHosts() {
  try {
    hosts.value = await api.hostsStatus();
    await app.refreshHosts();
  } catch (e) {
    app.toast('error', '读取 hosts 状态失败', errText(e));
  }
}

async function syncHosts() {
  hostsBusy.value = true;
  try {
    await app.syncHosts();
    await refreshHosts();
  } finally {
    hostsBusy.value = false;
  }
}

// 以管理员身份打开 hosts 文件（程序默认管理员运行，记事本继承管理员令牌，可直接保存）
async function openHostsEditor() {
  try {
    const r = await api.hostsOpenEditor();
    app.toast('success', '已打开 hosts 文件', r.message);
  } catch (e) {
    app.toast('error', '打开 hosts 文件失败', errText(e));
  }
}

const SYS_SERVICE_LABELS: Record<string, string> = {
  nginx: 'Nginx',
  apache: 'Apache',
  mysql: 'MySQL',
  mariadb: 'MariaDB',
};
function sysServiceLabel(kind: string): string {
  return SYS_SERVICE_LABELS[kind] ?? kind;
}
function sysServiceGroup(kind: string): string {
  return kind === 'nginx' || kind === 'apache' ? 'Web 引擎' : '数据库';
}

async function refreshSysServices() {
  try {
    sysServices.value = await api.serviceModeStatus();
  } catch (e) {
    app.toast('error', '读取系统服务状态失败', errText(e));
  }
}

async function installService(kind: string) {
  sysBusy.value[kind] = true;
  try {
    const r = await api.serviceModeInstall(kind);
    app.toast(r.ok ? 'success' : 'warn', '系统服务', r.message);
    if (r.output) console.info(r.output);
  } catch (e) {
    app.toast('error', '安装系统服务失败', errText(e));
  } finally {
    sysBusy.value[kind] = false;
    await refreshSysServices();
    await services.refresh();
  }
}

async function uninstallService(kind: string) {
  const svc = sysServices.value.find((x) => x.kind === kind);
  const ok = await confirmAction(`确认卸载 ${svc?.name ?? sysServiceLabel(kind)} 系统服务？卸载后该服务不再开机自启。`, {
    title: '卸载系统服务',
    okLabel: '卸载',
    cancelLabel: '取消',
  });
  if (!ok) return;
  sysBusy.value[kind] = true;
  try {
    const r = await api.serviceModeUninstall(kind);
    app.toast(r.ok ? 'success' : 'warn', '系统服务', r.message);
  } catch (e) {
    app.toast('error', '卸载系统服务失败', errText(e));
  } finally {
    sysBusy.value[kind] = false;
    await refreshSysServices();
    await services.refresh();
  }
}

</script>

<template>
  <div class="page">
    <div class="page-head">
      <div>
        <p>端口、启动项、PHP 参数、hosts 与开机自启服务。</p>
      </div>
    </div>

    <!-- 保存操作栏 -->
    <div class="card settings-save-bar">
      <div class="small muted">修改下方设置后点击保存；端口等变更在重启或重载对应服务后生效。</div>
      <div class="row" style="gap: 8px">
        <button class="btn btn-sm" type="button" @click="loadFromSettings">重置为已保存值</button>
        <button class="btn btn-sm btn-primary" :disabled="saving" @click="save">
          <span v-if="saving" class="spin" /> 保存设置
        </button>
      </div>
    </div>

    <!-- 外观 -->
    <div id="sec-appearance" class="card">
      <div class="card-title"><Icon name="theme" /> 外观</div>
      <div class="row-wrap" role="radiogroup" aria-label="界面主题">
        <div class="seg">
          <button type="button" class="seg-btn" :class="{ active: themeMode === 'system' }" role="radio" :aria-checked="themeMode === 'system'" @click="pickTheme('system')">跟随系统</button>
          <button type="button" class="seg-btn" :class="{ active: themeMode === 'light' }" role="radio" :aria-checked="themeMode === 'light'" @click="pickTheme('light')">浅色</button>
          <button type="button" class="seg-btn" :class="{ active: themeMode === 'dark' }" role="radio" :aria-checked="themeMode === 'dark'" @click="pickTheme('dark')">深色</button>
        </div>
        <span class="tiny muted">切换后立即生效，下次启动保持。</span>
      </div>
    </div>

    <!-- 数据目录 -->
    <div id="sec-data" class="card">
      <div class="card-title"><Icon name="folder" /> 数据目录与运行环境</div>
      <dl class="kv">
        <dt>数据根目录</dt>
        <dd class="mono">{{ app.info?.paths.root }}</dd>
        <dt>可执行文件</dt>
        <dd class="mono">{{ app.info?.exe }}</dd>
        <dt>系统</dt>
        <dd>Windows build {{ app.info?.os_build }} · VC++ 运行库 {{ app.info?.vcredist ?? '未检测到' }}</dd>
      </dl>
      <div class="row-wrap" style="margin-top: 12px">
        <button class="btn btn-sm" @click="api.appOpenDir('root')"><Icon name="folder" :size="13" /> 打开根目录</button>
        <button class="btn btn-sm" @click="api.appOpenDir('logs')">打开 logs</button>
        <button class="btn btn-sm" @click="api.appOpenDir('www')">打开 www</button>
        <button class="btn btn-sm" @click="api.appOpenDir('config')">打开 config</button>
        <button class="btn btn-sm" @click="api.appOpenDir('state')">打开 state</button>
      </div>
    </div>

    <!-- Composer 镜像源 -->
    <div id="sec-composer" class="card">
      <div class="card-title"><BrandIcon id="composer" :size="18" /> Composer 镜像源</div>
      <div class="field" style="max-width: 460px">
        <label for="set-composer-mirror">下载镜像源</label>
        <select id="set-composer-mirror" v-model="form.composer_mirror">
          <option value="auto">自动（推荐：腾讯云 → 阿里云 → 官方）</option>
          <option value="aliyun">阿里云</option>
          <option value="tencent">腾讯云</option>
          <option value="official">官方</option>
        </select>
        <span class="hint">用于「创建项目」下载 Composer 依赖时的默认镜像源，不修改全局 Composer 配置；在创建向导中可按次覆盖。</span>
      </div>
    </div>

    <!-- 存储与缓存 -->
    <div id="sec-storage" class="card">
      <div class="card-title">
        <Icon name="folder" /> 存储与缓存
        <span class="spacer" />
        <span v-if="storage" class="badge" :class="storage.download_bytes > 0 ? 'badge-blue' : ''">
          占用 {{ formatBytes(storage.download_bytes) }}
        </span>
      </div>
      <p class="small muted" style="margin: 0 0 12px">
        安装运行时、扩展时下载的安装包会缓存在数据目录，用于加速重装与离线安装。清理后可释放磁盘空间，不影响已安装的运行时、站点与数据库。
      </p>
      <div class="row-wrap" style="align-items: center">
        <button class="btn btn-sm" :disabled="cacheClearing" @click="clearDownloadCache">
          <span v-if="cacheClearing" class="spin" /> 清理下载缓存
        </button>
        <span v-if="storage" class="tiny muted">
          当前缓存：{{ formatBytes(storage.download_bytes) }}（{{ storage.download_files }} 个文件）
          <span class="mono">· {{ storage.cache_dir }}</span>
        </span>
      </div>
    </div>

    <!-- 端口设置 -->
    <div id="sec-ports" class="card">
      <div class="card-title"><Icon name="ports" /> 端口设置</div>
      <div class="form-grid">
        <div class="field full">
          <label>端口方案</label>
          <select :value="portPreset" @change="onPortPresetChange">
            <option v-for="p in PORT_PRESETS" :key="p.id" :value="p.id">{{ p.label }}</option>
            <option value="custom">自定义端口</option>
          </select>
          <span class="hint">Web 引擎、数据库与 Redis 的监听端口；保存后重启对应服务生效。</span>
        </div>
        <template v-if="portPreset === 'custom'">
          <div class="field">
            <label>Web 引擎 HTTP 端口（Nginx / Apache 共用）</label>
            <input v-model.number="form.engine_http_port" type="number" min="1" max="65535" />
          </div>
          <div class="field">
            <label>Web 引擎 HTTPS 端口</label>
            <input v-model.number="form.engine_https_port" type="number" min="1" max="65535" />
          </div>
          <div class="field">
            <label>MySQL 端口</label>
            <input v-model.number="form.mysql_port" type="number" min="1" max="65535" />
          </div>
          <div class="field">
            <label>MariaDB 端口（默认 3307，可与 MySQL 并存）</label>
            <input v-model.number="form.mariadb_port" type="number" min="1" max="65535" />
          </div>
          <div class="field">
            <label>Redis 端口</label>
            <input v-model.number="form.redis_port" type="number" min="1" max="65535" />
          </div>
        </template>
      </div>
    </div>

    <!-- 启动与性能 -->
    <div id="sec-startup" class="card">
      <div class="card-title"><Icon name="play" /> 启动与性能</div>
      <div class="form-grid">
        <div class="field full">
          <label>一键启动时自启的服务</label>
          <select :value="autoStartPreset" @change="onAutoStartPresetChange">
            <option v-for="p in AUTOSTART_PRESETS" :key="p.id" :value="p.id">{{ p.label }}</option>
            <option value="custom">自定义（下方勾选）</option>
          </select>
          <div v-if="autoStartPreset === 'custom'" class="row-wrap" style="margin-top: 8px">
            <label class="checkbox"><input v-model="form.auto_start.mysql" type="checkbox" /> MySQL</label>
            <label class="checkbox"><input v-model="form.auto_start.mariadb" type="checkbox" /> MariaDB</label>
            <label class="checkbox"><input v-model="form.auto_start.redis" type="checkbox" /> Redis</label>
            <label class="checkbox"><input v-model="form.auto_start.cli_projects" type="checkbox" /> CLI 项目</label>
          </div>
          <span class="hint">{{ autoStartPresetHint }}（Web 引擎与站点使用的 PHP 始终随一键启动）</span>
        </div>
        <div class="field">
          <label>PHP 子进程数</label>
          <select :value="spawnerPreset" @change="onSpawnerPresetChange">
            <option v-for="p in SPAWNER_PRESETS" :key="p.id" :value="p.id">{{ p.label }}</option>
            <option value="custom">自定义</option>
          </select>
          <input
            v-if="spawnerPreset === 'custom'"
            v-model="form.php_fcgi_children"
            type="text"
            placeholder="4+16"
            style="margin-top: 8px"
          />
        </div>
        <div class="field">
          <label>数据库 root 密码</label>
          <input v-model="form.db_root_password" type="text" placeholder="root" />
          <span class="hint">默认 root；只允许字母、数字与 _ @ . -，首次启动数据库时设置</span>
        </div>
      </div>
    </div>

    <!-- 托盘与开机启动 -->
    <div id="sec-tray" class="card">
      <div class="card-title"><Icon name="tray" /> 托盘与开机启动</div>
      <div class="col" style="gap: 10px">
        <div>
          <label class="checkbox">
            <input v-model="form.close_to_tray" type="checkbox" /> 关闭窗口时最小化到托盘
          </label>
        </div>
        <div>
          <label class="checkbox">
            <input v-model="autostart" type="checkbox" /> 开机自动启动
          </label>
        </div>
      </div>
    </div>

    <!-- PHP 参数 -->
    <div id="sec-php" class="card">
      <div class="card-title"><Icon name="terminal" /> PHP 参数</div>
      <p class="small muted" style="margin: 0 0 10px">
        对所有已安装的 PHP 版本生效（例如 memory_limit = 512M）；保存后自动写入各版本 php.ini。
      </p>
      <div class="col">
        <div v-for="(row, i) in form.iniOverrides" :key="i" class="row">
          <input v-model="row.key" type="text" placeholder="参数名（如 memory_limit）" style="max-width: 260px" />
          <input v-model="row.value" type="text" placeholder="值（如 512M）" />
          <button class="btn btn-sm btn-danger" type="button" @click="removeOverride(i)"><Icon name="trash" :size="13" /></button>
        </div>
        <div>
          <button class="btn btn-sm" type="button" @click="addOverride"><Icon name="plus" :size="13" /> 添加覆盖项</button>
        </div>
      </div>
    </div>

    <!-- hosts -->
    <div id="sec-hosts" class="card">
      <div class="card-title">
        <Icon name="upload" /> hosts 管理
        <span class="spacer" />
        <button class="btn btn-sm" @click="openHostsEditor"><Icon name="edit" :size="13" /> 以管理员身份打开 hosts 文件</button>
        <button class="btn btn-sm" @click="refreshHosts"><Icon name="refresh" :size="13" /> 刷新</button>
        <button class="btn btn-sm btn-primary" :disabled="hostsBusy" @click="syncHosts">
          <span v-if="hostsBusy" class="spin" /><Icon v-else name="upload" :size="13" /> 同步到 hosts
        </button>
      </div>
      <div class="field" style="margin-bottom: 12px">
        <label class="checkbox">
          <input v-model="form.hosts_auto_sync" type="checkbox" /> 自动同步 hosts
        </label>
        <span class="hint">创建 / 修改 / 删除站点、迁移站点时自动写入 hosts（默认开启；写入失败不影响操作）</span>
      </div>
      <div v-if="hosts" class="col">
        <div class="row-wrap">
          <span class="badge" :class="hostsBadge.cls">
            {{ hostsBadge.text }}
          </span>
          <span class="badge" :class="hostsDiffCount ? 'badge-amber' : 'badge-green'">
            {{ hostsDiffCount ? `待同步 ${hostsDiffCount} 条` : '标记块已是最新' }}
          </span>
          <span class="mono tiny muted">{{ hosts.hosts_path }}</span>
        </div>
        <div class="grid grid-2">
          <div>
            <div class="small" style="font-weight: 600; margin-bottom: 6px">当前标记块内条目（{{ hosts.managed_entries.length }}）</div>
            <div class="table-wrap" style="max-height: 200px">
              <table class="table">
                <thead><tr><th>IP</th><th>域名</th></tr></thead>
                <tbody>
                  <tr v-for="e in hosts.managed_entries" :key="e.host"><td class="mono">{{ e.ip }}</td><td>{{ e.host }}</td></tr>
                  <tr v-if="hosts.managed_entries.length === 0"><td colspan="2" class="empty">标记块为空</td></tr>
                </tbody>
              </table>
            </div>
          </div>
          <div>
            <div class="small" style="font-weight: 600; margin-bottom: 6px">待写入条目（{{ hosts.pending_entries.length }}）</div>
            <div class="table-wrap" style="max-height: 200px">
              <table class="table">
                <thead><tr><th>IP</th><th>域名</th></tr></thead>
                <tbody>
                  <tr v-for="e in hosts.pending_entries" :key="e.host"><td class="mono">{{ e.ip }}</td><td>{{ e.host }}</td></tr>
                  <tr v-if="hosts.pending_entries.length === 0"><td colspan="2" class="empty">无待写入条目</td></tr>
                </tbody>
              </table>
            </div>
            <template v-if="hosts.obsolete_entries.length">
              <div class="small" style="font-weight: 600; margin: 10px 0 6px">
                待移除条目（{{ hosts.obsolete_entries.length }}）
                <span class="tiny muted" style="font-weight: 400">同步后从 hosts 标记块移除</span>
              </div>
              <div class="table-wrap" style="max-height: 130px">
                <table class="table">
                  <thead><tr><th>IP</th><th>域名</th></tr></thead>
                  <tbody>
                    <tr v-for="e in hosts.obsolete_entries" :key="e.host"><td class="mono">{{ e.ip }}</td><td>{{ e.host }}</td></tr>
                  </tbody>
                </table>
              </div>
            </template>
          </div>
        </div>
      </div>
    </div>

    <!-- 本地 HTTPS 根证书 -->
    <div id="sec-ssl" class="card">
      <div class="card-title">
        <Icon name="lock" /> 本地 HTTPS 证书
        <span class="spacer" />
        <span class="badge" :class="ca?.trusted ? 'badge-green' : ''">
          {{ ca?.trusted ? '已受信任' : ca?.exists ? '未受信任' : '尚未生成' }}
        </span>
      </div>
      <p class="small muted" style="margin: 0 0 10px">
        启用 HTTPS 的站点使用本机根证书签发证书。安装并信任根证书后，浏览器访问这些站点不再提示「证书无效」。
      </p>
      <dl v-if="ca?.exists" class="kv">
        <dt>根证书文件</dt>
        <dd class="mono break">{{ ca.cert_path }}</dd>
        <dt>证书指纹</dt>
        <dd class="mono break">{{ ca.thumbprint }}</dd>
        <dt>HTTPS 站点</dt>
        <dd>{{ ca.https_sites }} 个</dd>
      </dl>
      <div class="row-wrap" style="margin-top: 12px">
        <button class="btn btn-sm btn-primary" :disabled="caBusy" @click="trustCa">
          <span v-if="caBusy" class="spin" /><Icon v-else name="check" :size="13" /> 安装并信任证书
        </button>
        <button v-if="ca?.trusted" class="btn btn-sm" :disabled="caBusy" @click="untrustCa">取消信任</button>
        <button class="btn btn-sm" :disabled="caBusy" @click="refreshCa"><Icon name="refresh" :size="13" /> 刷新</button>
      </div>
      <div class="tiny muted" style="margin-top: 8px">
        若浏览器（如 Firefox）仍提示不受信任，请在浏览器设置中信任系统证书，或手动导入上面的根证书文件。
      </div>
    </div>

    <!-- 开机自启（系统服务） -->
    <div id="sec-services" class="card">
      <div class="card-title">
        <Icon name="runtimes" /> 开机自启（系统服务，可选）
        <span class="spacer" />
        <button class="btn btn-sm" @click="refreshSysServices"><Icon name="refresh" :size="13" /> 刷新状态</button>
      </div>
      <div class="alert alert-info">
        <Icon name="info" :size="15" />
        <div>
          <strong>安装为系统服务后会自动开机自启，关闭 PHPDevo 后仍继续提供服务。</strong>
        </div>
      </div>
      <div class="table-wrap" style="margin-top: 12px">
        <table class="table">
          <thead>
            <tr><th>类别</th><th>服务</th><th>服务名</th><th>状态</th><th>开机自启</th><th>操作</th></tr>
          </thead>
          <tbody>
            <tr v-for="s in sysServices" :key="s.name">
              <td>{{ sysServiceGroup(s.kind) }}</td>
              <td>{{ sysServiceLabel(s.kind) }}</td>
              <td class="mono">{{ s.name }}</td>
              <td>
                <StatusBadge :state="s.installed ? (s.state === 'RUNNING' ? 'running' : 'installed') : 'not_installed'" :label="s.installed ? s.state : '未安装'" />
              </td>
              <td>
                <span v-if="s.installed" class="badge badge-green">已开启</span>
                <span v-else class="badge">未开启</span>
              </td>
              <td>
                <div class="actions">
                  <button
                    v-if="!s.installed"
                    class="btn btn-sm btn-primary"
                    :disabled="sysBusy[s.kind]"
                    @click="installService(s.kind)"
                  >
                    <span v-if="sysBusy[s.kind]" class="spin" /> 安装为系统服务
                  </button>
                  <button
                    v-else
                    class="btn btn-sm btn-danger"
                    :disabled="sysBusy[s.kind]"
                    @click="uninstallService(s.kind)"
                  >
                    <span v-if="sysBusy[s.kind]" class="spin" /> 卸载服务
                  </button>
                </div>
              </td>
            </tr>
            <tr v-if="sysServices.length === 0">
              <td colspan="6" class="empty">未能读取系统服务状态</td>
            </tr>
          </tbody>
        </table>
      </div>
    </div>

    <!-- 软件更新 -->
    <div id="sec-update" class="card">
      <div class="card-title"><Icon name="download" /> 软件更新</div>
      <div class="row-wrap" style="gap: 10px; align-items: center">
        <span class="badge">当前版本 v{{ app.info?.version }}</span>
        <button
          class="btn btn-sm btn-primary"
          :disabled="update.checking || update.installing"
          @click="update.checkUpdate(false)"
        >
          <span v-if="update.checking" class="spin" />
          <Icon v-else name="refresh" :size="13" />
          {{ update.checking ? '检查中…' : '检查更新' }}
        </button>
        <span v-if="update.checkedAt" class="tiny muted">上次检查：{{ update.checkedAt }}</span>
      </div>

      <div v-if="update.info" class="update-box">
        <div class="row-wrap" style="justify-content: space-between; align-items: center; gap: 8px">
          <strong>发现新版本 v{{ update.info.version }}</strong>
          <span class="tiny muted">
            当前 v{{ update.info.currentVersion }}<template v-if="update.info.date"> · {{ update.info.date }}</template>
          </span>
        </div>
        <pre v-if="update.info.body" class="update-notes">{{ update.info.body }}</pre>
        <div class="row-wrap" style="gap: 10px; align-items: center; margin-top: 10px">
          <button class="btn btn-primary" :disabled="update.installing" @click="update.installUpdate()">
            <span v-if="update.installing" class="spin" />
            <Icon v-else name="download" :size="14" />
            {{
              update.installing
                ? update.progress.phase === 'installing' || update.progress.phase === 'done'
                  ? '正在安装并重启…'
                  : '正在下载更新…'
                : `下载并更新到 v${update.info.version}`
            }}
          </button>
          <span v-if="update.installing && update.progress.phase === 'downloading'" class="small muted">
            已下载 {{ formatBytes(update.progress.downloaded) }}
            <template v-if="update.progress.total"> / {{ formatBytes(update.progress.total) }}</template>
          </span>
        </div>
        <div v-if="update.installing" class="update-bar">
          <div
            v-if="update.progress.total > 0"
            class="update-bar-fill"
            :style="{ width: Math.min(100, Math.round((update.progress.downloaded / update.progress.total) * 100)) + '%' }"
          />
          <div v-else class="update-bar-fill indeterminate" />
        </div>
      </div>

      <div v-if="update.error" class="alert alert-warn" style="margin-top: 10px">
        {{ update.error }}。可稍后重试；若长期无法连接发布页，请检查网络后再次点击「检查更新」。
      </div>
    </div>

    <!-- 关于 -->
    <div id="sec-about" class="card">
      <div class="card-title"><Icon name="info" /> 关于</div>
      <dl class="kv">
        <dt>软件</dt>
        <dd>{{ app.info?.name }} v{{ app.info?.version }}</dd>
        <dt>GitHub</dt>
        <dd>
          <a :href="PROJECT_URL" @click.prevent="openProjectUrl">{{ PROJECT_URL.replace('https://', '') }}</a>
        </dd>
        <dt>用途</dt>
        <dd>管理本机 PHP 开发环境：安装与启停 Web 引擎、PHP、数据库，创建和管理站点与 CLI 项目。</dd>
        <dt>数据目录</dt>
        <dd class="mono">{{ app.info?.paths.root }}</dd>
        <dt>系统环境</dt>
        <dd>Windows build {{ app.info?.os_build }} · VC++ 运行库 {{ app.info?.vcredist ?? '未检测到' }}</dd>
        <dt>运行权限</dt>
        <dd>{{ app.info?.elevated ? '管理员（已提权）' : '标准权限（无法修改 hosts / 管理服务，请以管理员身份运行）' }}</dd>
      </dl>
    </div>
  </div>
</template>
