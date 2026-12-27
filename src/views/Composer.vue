<script setup lang="ts">
import { computed, onMounted, ref } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import Icon from '../components/Icon.vue';
import { api } from '../api/ipc';
import { onComposerOutput } from '../api/events';
import { useEvent } from '../composables/useEvent';
import { useAppStore } from '../stores/app';
import { useSitesStore } from '../stores/sites';
import { useRuntimesStore } from '../stores/runtimes';
import { errText } from '../types/models';

const app = useAppStore();
const sites = useSitesStore();
const runtimes = useRuntimesStore();
const route = useRoute();
const router = useRouter();

const target = ref('');
const composerArgs = ref('install');
const composerRunning = ref(false);
const composerLines = ref<string[]>([]);
const composerTail = ref('');

const PRESETS = [
  { label: '安装依赖', args: 'install' },
  { label: '更新依赖', args: 'update' },
  { label: '生成自动加载', args: 'dump-autoload' },
];

const selected = computed(() => sites.list.find((s) => s.id === target.value) ?? null);
const composerInstalled = computed(() => runtimes.list.some((r) => r.id === 'composer' && r.installed));

useEvent(() =>
  onComposerOutput((o) => {
    if (o.site_id !== target.value) return;
    composerLines.value.push(`${o.stream === 'err' ? '[err] ' : ''}${o.line}`);
    if (composerLines.value.length > 500) {
      composerLines.value.splice(0, composerLines.value.length - 500);
    }
  }),
);

onMounted(async () => {
  await Promise.all([sites.refresh(), runtimes.refresh()]);
  const q = typeof route.query.site === 'string' ? route.query.site : '';
  if (q && sites.list.some((s) => s.id === q)) {
    target.value = q;
  } else if (!target.value) {
    target.value = sites.list.find((s) => s.id !== '__phpmyadmin')?.id ?? sites.list[0]?.id ?? '';
  }
});

function usePreset(args: string) {
  composerArgs.value = args;
}

async function runComposer() {
  if (!target.value) {
    app.toast('warn', '请先选择要运行 Composer 的站点或 CLI 项目');
    return;
  }
  composerRunning.value = true;
  composerLines.value = [];
  composerTail.value = '';
  try {
    const raw = composerArgs.value.trim();
    const args = raw ? raw.split(/\s+/) : [];
    const res = await api.composerRun(target.value, args);
    composerTail.value = res.output_tail;
    app.toast(res.code === 0 ? 'success' : 'error', 'Composer 执行完成', `退出码 ${res.code}`);
  } catch (e) {
    app.toast('error', 'Composer 执行失败', errText(e));
  } finally {
    composerRunning.value = false;
  }
}
</script>

<template>
  <div class="page">
    <div class="page-head">
      <div>
        <p>为站点或 CLI 项目运行 Composer 命令（安装依赖、更新、生成自动加载等），实时查看输出。</p>
      </div>
    </div>

    <div v-if="!composerInstalled" class="alert alert-warn">
      <Icon name="warning" :size="16" />
      <div style="flex: 1">尚未安装 Composer，请先到「运行时 → 工具」安装 Composer。</div>
      <button class="btn btn-sm btn-primary" @click="router.push('/runtimes')">去安装</button>
    </div>

    <div class="card">
      <div class="card-title"><Icon name="terminal" /> 运行 Composer</div>
      <div class="composer-form">
        <div class="field">
          <label>目标项目</label>
          <select v-model="target" :disabled="composerRunning">
            <optgroup v-if="sites.webSites.length" label="站点">
              <option v-for="s in sites.webSites" :key="s.id" :value="s.id">{{ s.name }}（{{ s.id }}）</option>
            </optgroup>
            <optgroup v-if="sites.cliSites.length" label="CLI 项目">
              <option v-for="s in sites.cliSites" :key="s.id" :value="s.id">{{ s.name }}（{{ s.id }}）</option>
            </optgroup>
          </select>
          <span v-if="selected" class="hint break mono">{{ selected.root }}</span>
        </div>
        <div class="field">
          <label>命令</label>
          <div class="row-wrap">
            <input
              v-model="composerArgs"
              type="text"
              placeholder="输入 Composer 参数（如 install、require vendor/package）"
              :disabled="composerRunning"
              @keyup.enter="runComposer"
            />
            <button class="btn btn-primary" :disabled="composerRunning || !target" @click="runComposer">
              <span v-if="composerRunning" class="spin" /><Icon v-else name="play" :size="13" /> 运行
            </button>
          </div>
          <div class="row-wrap composer-presets">
            <button
              v-for="p in PRESETS"
              :key="p.args"
              class="btn btn-sm"
              :disabled="composerRunning"
              @click="usePreset(p.args)"
            >
              {{ p.label }}（{{ p.args }}）
            </button>
          </div>
        </div>
      </div>
    </div>

    <div class="card">
      <div class="card-title">
        <Icon name="logs" /> 实时输出
        <span class="spacer" />
        <span v-if="composerRunning" class="tiny muted"><span class="spin" /> 正在运行…</span>
      </div>
      <pre class="log-viewer" style="min-height: 220px; max-height: 420px">{{
        composerLines.join('\n') || (composerRunning ? '正在运行…' : '运行后在此查看输出')
      }}</pre>
      <details v-if="composerTail" style="margin-top: 10px">
        <summary class="small muted" style="cursor: pointer">查看输出摘要</summary>
        <pre class="log-viewer" style="margin-top: 6px; min-height: 80px; max-height: 200px">{{ composerTail }}</pre>
      </details>
    </div>
  </div>
</template>

<style scoped>
.composer-form {
  display: grid;
  grid-template-columns: minmax(240px, 1fr) minmax(0, 1.6fr);
  gap: 14px;
  align-items: start;
}
.composer-form input {
  flex: 1;
  min-width: 200px;
}
.composer-presets {
  margin-top: 8px;
}
@media (max-width: 860px) {
  .composer-form {
    grid-template-columns: 1fr;
  }
}
</style>
