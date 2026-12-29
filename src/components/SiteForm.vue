<script setup lang="ts">
import { computed, reactive, ref, watch } from 'vue';
import { open } from '@tauri-apps/plugin-dialog';
import type { AddressMode, Site, SiteInput, SiteKind, SitePatch } from '../types/models';
import Icon from './Icon.vue';

const props = defineProps<{
  mode: 'create' | 'edit';
  initial?: Site | null;
  phpVersions: string[];
  groupOptions?: string[];
  busy?: boolean;
}>();
const emit = defineEmits<{
  (e: 'submit', payload: SiteInput | SitePatch): void;
  (e: 'cancel'): void;
  (e: 'reveal', path: string): void;
}>();

const form = reactive({
  id: '',
  name: '',
  group: '',
  kind: 'php' as SiteKind,
  root: '',
  hostsText: '',
  addressMode: 'hosts' as AddressMode,
  listenPort: '' as string | number,
  phpVersion: '',
  enabled: true,
  httpsEnabled: false,
});

const error = ref('');

function reset() {
  const s = props.initial;
  if (props.mode === 'edit' && s) {
    form.id = s.id;
    form.name = s.name;
    form.group = s.group ?? '';
    form.kind = s.kind === 'static' ? 'static' : 'php';
    form.root = s.root;
    form.hostsText = s.hosts.join('\n');
    form.addressMode = s.address_mode;
    form.listenPort = s.address_mode === 'port' ? s.listen_port : '';
    form.phpVersion = s.php_version ?? '';
    form.enabled = s.enabled;
    form.httpsEnabled = s.https_enabled ?? false;
  } else {
    form.id = '';
    form.name = '';
    form.group = '';
    form.kind = 'php';
    form.root = '';
    form.hostsText = '';
    form.addressMode = 'hosts';
    form.listenPort = '';
    // 不再读取设置里的“默认 PHP”，创建时取已安装版本中排序第一个
    form.phpVersion = props.phpVersions[0] || '';
    form.enabled = true;
    form.httpsEnabled = false;
  }
  error.value = '';
}

watch(() => props.initial, reset, { immediate: true });

const slugPreview = computed(() => {
  const raw = form.name.trim().toLowerCase();
  let out = '';
  let dash = false;
  for (const ch of raw) {
    if (/[a-z0-9]/.test(ch)) {
      out += ch;
      dash = false;
    } else if (!dash && out) {
      out += '-';
      dash = true;
    }
  }
  out = out.replace(/-+$/g, '').slice(0, 64).replace(/-+$/g, '');
  return out || 'site';
});

const phpOptions = computed(() => {
  const set = new Set(props.phpVersions);
  if (form.phpVersion) set.add(form.phpVersion);
  return Array.from(set).sort();
});

const groupChoices = computed(() => props.groupOptions ?? []);

async function pickRoot() {
  try {
    const picked = await open({ directory: true, multiple: false, title: '选择站点根目录' });
    if (typeof picked === 'string') form.root = picked;
  } catch {
    /* 对话框不可用时忽略 */
  }
}

function parseHosts(): string[] {
  return form.hostsText
    .split(/[\s,;]+/)
    .map((h) => h.trim().toLowerCase())
    .filter((h) => h.length > 0);
}

function submit() {
  error.value = '';
  if (!form.name.trim()) {
    error.value = '请填写站点名称';
    return;
  }
  const port = form.listenPort === '' ? undefined : Number(form.listenPort);
  if (form.addressMode === 'port' && port !== undefined && (!Number.isInteger(port) || port < 1024 || port > 65535)) {
    error.value = '访问端口需为 1024–65535 的整数（留空则自动分配）';
    return;
  }
  if (props.mode === 'create') {
    const input: SiteInput = {
      id: form.id.trim() ? form.id.trim().toLowerCase() : null,
      name: form.name.trim(),
      group: form.group.trim() || null,
      kind: form.kind,
      root: form.root.trim() ? form.root.trim() : null,
      hosts: form.addressMode === 'hosts' ? parseHosts() : [],
      php_version: form.kind === 'php' ? form.phpVersion || null : null,
      address_mode: form.addressMode,
      listen_port: form.addressMode === 'port' && port !== undefined ? port : null,
      enabled: form.enabled,
      https_enabled: form.httpsEnabled,
      force_https: form.httpsEnabled && form.addressMode === 'hosts',
    };
    emit('submit', input);
  } else {
    const patch: SitePatch = {
      name: form.name.trim(),
      group: form.group.trim(),
      root: form.root.trim(),
      kind: form.kind,
      hosts: form.addressMode === 'hosts' ? parseHosts() : [],
      php_version: form.kind === 'php' ? form.phpVersion : undefined,
      address_mode: form.addressMode,
      enabled: form.enabled,
      https_enabled: form.httpsEnabled,
      force_https: form.httpsEnabled && form.addressMode === 'hosts',
    };
    if (form.addressMode === 'port' && port !== undefined) patch.listen_port = port;
    emit('submit', patch);
  }
}
</script>

<template>
  <form class="card" @submit.prevent="submit">
    <div class="form-grid">
      <div class="field">
        <label>站点名称 *</label>
        <input v-model="form.name" type="text" placeholder="例如：My App" :disabled="busy" />
      </div>
      <div class="field">
        <label>分组</label>
        <input
          v-model="form.group"
          type="text"
          list="site-group-options"
          placeholder="例如：公司项目（留空为未分组）"
          maxlength="30"
          :disabled="busy"
        />
        <datalist id="site-group-options">
          <option v-for="g in groupChoices" :key="g" :value="g" />
        </datalist>
        <span class="hint">用于在站点列表中按分组筛选，最多 30 个字符</span>
      </div>
      <div class="field">
        <label>站点标识</label>
        <input
          v-model="form.id"
          type="text"
          :placeholder="mode === 'create' ? `留空自动生成：${slugPreview}` : ''"
          :disabled="busy || mode === 'edit'"
        />
        <span class="hint">仅支持小写字母、数字和 -，长度 1–64{{ mode === 'edit' ? '；创建后不可修改' : '' }}</span>
      </div>
      <div class="field">
        <label>类型</label>
        <select v-model="form.kind" :disabled="busy || mode === 'edit'">
          <option value="php">PHP</option>
          <option value="static">静态站点</option>
        </select>
      </div>
      <div v-if="form.kind === 'php'" class="field">
        <label>PHP 版本 *</label>
        <select v-model="form.phpVersion" :disabled="busy">
          <option v-if="phpOptions.length === 0" value="">尚未安装 PHP（请先到「运行时」安装）</option>
          <option v-for="v in phpOptions" :key="v" :value="v">
            PHP {{ v }}{{ phpVersions.includes(v) ? '' : '（未安装）' }}
          </option>
        </select>
        <span class="hint">
          {{ phpOptions.length === 0 ? '尚未安装 PHP，请先前往「运行时」安装后再创建站点。' : '' }}
        </span>
      </div>
      <div class="field full">
        <label>根目录</label>
        <div class="row-wrap">
          <input v-model="form.root" type="text" placeholder="留空则使用默认目录" :disabled="busy" style="flex: 1; min-width: 260px" />
          <button type="button" class="btn" :disabled="busy" @click="pickRoot"><Icon name="folder" :size="14" /> 选择目录</button>
          <button
            v-if="mode === 'edit' && form.root"
            type="button"
            class="btn"
            :disabled="busy"
            title="在文件资源管理器中显示站点根目录"
            @click="emit('reveal', form.root)"
          >
            <Icon name="folder" :size="14" /> 在文件资源管理器中显示
          </button>
        </div>
        <span class="hint">目录需已存在，留空时会自动创建；删除站点时可选择是否同时删除此目录（默认保留）</span>
      </div>
      <div class="field">
        <label>访问方式</label>
        <div class="col">
          <label class="checkbox"><input v-model="form.addressMode" type="radio" value="hosts" :disabled="busy" /> 域名访问（推荐）</label>
          <label class="checkbox"><input v-model="form.addressMode" type="radio" value="port" :disabled="busy" /> 端口访问（无需配置域名）</label>
        </div>
      </div>
      <div v-if="form.addressMode === 'port'" class="field">
        <label>访问端口</label>
        <input v-model="form.listenPort" type="number" placeholder="留空自动从 8081 起分配" :disabled="busy" />
      </div>
      <div v-if="form.addressMode === 'hosts'" class="field full">
        <label>域名（每行一个）</label>
        <textarea
          v-model="form.hostsText"
          rows="3"
          :placeholder="`${(form.id || slugPreview)}.test`"
          :disabled="busy"
        />
      </div>
      <div class="field full">
        <label>HTTPS</label>
        <div class="col">
          <label class="checkbox">
            <input v-model="form.httpsEnabled" type="checkbox" :disabled="busy" /> 启用 HTTPS（自动生成证书，HTTP 自动跳转到 HTTPS）
          </label>
        </div>
        <span class="hint">
          {{ form.addressMode === 'port' ? '端口访问模式下该端口将直接使用 HTTPS。' : '关闭后仅通过 HTTP 访问，同时停止提供 HTTPS 并移除跳转。' }}
        </span>
      </div>
      <div class="field">
        <label>状态</label>
        <label class="checkbox"><input v-model="form.enabled" type="checkbox" :disabled="busy" /> 启用站点</label>
      </div>
    </div>

    <div v-if="error" class="alert alert-error" style="margin-top: 12px">{{ error }}</div>

    <div class="row" style="margin-top: 16px; justify-content: flex-end">
      <button type="button" class="btn" :disabled="busy" @click="emit('cancel')">取消</button>
      <button type="submit" class="btn btn-primary" :disabled="busy">
        <span v-if="busy" class="spin" />
        {{ mode === 'create' ? '创建站点' : '保存修改' }}
      </button>
    </div>
  </form>
</template>
