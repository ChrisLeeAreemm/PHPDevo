<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { open } from '@tauri-apps/plugin-dialog';
import { useRouter } from 'vue-router';
import { api } from '../api/ipc';
import {
  errText,
  type CliRuntimeChoice,
  type ImportOutcome,
  type ProjectDetection,
  type Site,
} from '../types/models';
import { useAppStore } from '../stores/app';
import Icon from './Icon.vue';

const props = defineProps<{ visible: boolean }>();
const emit = defineEmits<{ (e: 'close'): void; (e: 'imported', site: Site): void }>();

const router = useRouter();
const app = useAppStore();

const step = ref<1 | 2 | 3>(1);
const path = ref('');
const detecting = ref(false);
const detection = ref<ProjectDetection | null>(null);
const runtime = ref<CliRuntimeChoice>('auto');
const importing = ref(false);
const outcome = ref<ImportOutcome | null>(null);
const error = ref('');

function reset() {
  step.value = 1;
  path.value = '';
  detection.value = null;
  runtime.value = 'auto';
  outcome.value = null;
  error.value = '';
  importing.value = false;
}

watch(
  () => props.visible,
  (v) => {
    if (v) reset();
  },
);

async function pickDir() {
  try {
    const p = await open({ directory: true, multiple: false, title: '选择项目目录' });
    if (typeof p === 'string') path.value = p;
  } catch {
    /* ignore */
  }
}

async function detect() {
  if (!path.value.trim()) {
    error.value = '请填写或选择项目目录';
    return;
  }
  error.value = '';
  detecting.value = true;
  detection.value = null;
  outcome.value = null;
  try {
    const d = await api.projectDetect(path.value.trim());
    detection.value = d;
    if (d.framework === 'unknown') {
      error.value = '无法识别该项目，请选择正确的 PHP 项目目录后重试。';
      return;
    }
    runtime.value = 'auto';
    step.value = 2;
  } catch (e) {
    error.value = errText(e);
  } finally {
    detecting.value = false;
  }
}

interface Choice {
  value: CliRuntimeChoice;
  title: string;
  desc: string;
}

const runtimeChoices = computed<Choice[]>(() => {
  const d = detection.value;
  if (!d) return [];
  return [
    {
      value: 'auto',
      title: '自动（推荐）',
      desc: '使用 PHP 直接运行，无需额外安装组件。',
    },
    {
      value: 'php_cli',
      title: 'PHP 直接运行',
      desc: '使用 PHP 运行项目自带的启动脚本。',
    },
  ];
});

async function doImport() {
  error.value = '';
  importing.value = true;
  try {
    const out = await api.projectImport(path.value.trim(), { runtime: runtime.value });
    outcome.value = out;
    step.value = 3;
    if (out.site) {
      for (const w of out.warnings) app.toast('warn', '导入提示', w);
      emit('imported', out.site);
    }
  } catch (e) {
    error.value = errText(e);
  } finally {
    importing.value = false;
  }
}

const needInstallText = computed(() => {
  const n = outcome.value?.need_install;
  if (!n) return '';
  if (n.startsWith('php:')) return `没有满足版本要求的 PHP（${n.slice(4)}），请先在「运行时」安装 PHP`;
  return `需要先安装：${n}`;
});

const installBusy = computed(() => false);

async function installNeeded() {
  const n = outcome.value?.need_install;
  if (!n) return;
  if (n.startsWith('php:')) {
    emit('close');
    router.push('/runtimes');
  }
}

function goRuntimes() {
  emit('close');
  router.push('/runtimes');
}
</script>

<template>
  <div v-if="visible" class="modal-mask" @click.self="emit('close')">
    <div class="modal modal-lg">
      <div class="modal-head">
        <span>导入 CLI 项目</span>
        <span class="spacer" />
        <button class="btn btn-ghost btn-icon" @click="emit('close')"><Icon name="close" :size="14" /></button>
      </div>
      <div class="modal-body">
        <div class="wizard-steps">
          <span class="step" :class="{ active: step === 1, done: step > 1 }"><span class="step-num">1</span> 选择并检测项目</span>
          <span class="muted">›</span>
          <span class="step" :class="{ active: step === 2, done: step > 2 }"><span class="step-num">2</span> 选择运行时</span>
          <span class="muted">›</span>
          <span class="step" :class="{ active: step === 3 }"><span class="step-num">3</span> 完成 / 引导安装</span>
        </div>

        <div v-if="error" class="alert alert-error">{{ error }}</div>

        <!-- Step 1 -->
        <template v-if="step === 1">
          <div class="field">
            <label>项目目录（包含 composer.json）</label>
            <div class="row">
              <input v-model="path" type="text" placeholder="例如：D:\www\webman-demo" :disabled="detecting" @keyup.enter="detect" />
              <button class="btn" :disabled="detecting" @click="pickDir"><Icon name="folder" :size="14" /> 选择目录</button>
            </div>
            <span class="hint">支持 Webman（Workerman）常驻项目</span>
          </div>
          <div class="alert alert-info">
            项目启动后可通过本机地址访问，无需创建站点；停止项目时会结束它的全部子进程。
          </div>
        </template>

        <!-- Step 2 -->
        <template v-if="step === 2 && detection">
          <div class="card" style="box-shadow: none">
            <div class="card-title">检测结果</div>
            <dl class="kv">
              <dt>类型</dt>
              <dd><span class="badge badge-violet">CLI 项目</span></dd>
              <dt>访问端口</dt>
              <dd class="mono">{{ detection.port }}</dd>
              <dt>PHP 版本要求</dt>
              <dd>{{ detection.required_php ?? '无特殊要求' }}</dd>
            </dl>
            <div v-if="detection.warnings.length" class="col" style="margin-top: 10px">
              <div v-for="(w, i) in detection.warnings" :key="i" class="alert alert-warn">
                <Icon name="warning" :size="15" /> {{ w }}
              </div>
            </div>
          </div>

          <div class="field">
            <label>运行时选择</label>
            <div class="radio-cards">
              <label
                v-for="c in runtimeChoices"
                :key="c.value"
                class="radio-card"
                :class="{ active: runtime === c.value }"
              >
                <input v-model="runtime" type="radio" :value="c.value" />
                <div>
                  <div class="rc-title">{{ c.title }}</div>
                  <div class="rc-desc">{{ c.desc }}</div>
                </div>
              </label>
            </div>
          </div>
        </template>

        <!-- Step 3 -->
        <template v-if="step === 3 && outcome">
          <template v-if="outcome.site">
            <div class="alert alert-success">
              <Icon name="check" :size="16" />
              <div>
                <strong>导入成功：{{ outcome.site.name }}</strong><br />
                访问地址：<span class="mono">http://127.0.0.1:{{ outcome.site.cli?.port }}</span><br />
                已添加到「CLI 项目」，点击「启动」即可运行。
              </div>
            </div>
            <div v-for="(w, i) in outcome.warnings" :key="i" class="alert alert-warn">
              <Icon name="warning" :size="15" /> {{ w }}
            </div>
          </template>

          <template v-else-if="outcome.need_install">
            <div class="alert alert-warn">
              <Icon name="warning" :size="16" />
              <div style="flex: 1">
                <strong>需要安装前置运行时：{{ outcome.need_install }}</strong><br />
                {{ needInstallText }}
              </div>
            </div>
            <div class="row-wrap">
              <button class="btn btn-primary" :disabled="installBusy" @click="installNeeded">
                <span v-if="installBusy" class="spin" />
                <Icon v-else name="download" :size="14" />
                {{ outcome.need_install.startsWith('php:') ? '前往「运行时」安装 PHP' : '立即安装' }}
              </button>
              <button class="btn" :disabled="importing" @click="doImport">
                <Icon name="refresh" :size="14" /> 安装完成后重试导入
              </button>
              <button class="btn btn-ghost" @click="goRuntimes">打开运行时页</button>
            </div>
          </template>
        </template>
      </div>
      <div class="modal-foot">
        <template v-if="step === 1">
          <button class="btn" @click="emit('close')">取消</button>
          <button class="btn btn-primary" :disabled="detecting" @click="detect">
            <span v-if="detecting" class="spin" /> 检测项目
          </button>
        </template>
        <template v-else-if="step === 2">
          <button class="btn" :disabled="importing" @click="step = 1">上一步</button>
          <button class="btn btn-primary" :disabled="importing" @click="doImport">
            <span v-if="importing" class="spin" /> 导入项目
          </button>
        </template>
        <template v-else>
          <button class="btn btn-primary" @click="emit('close')">完成</button>
        </template>
      </div>
    </div>
  </div>
</template>
