<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref, watch } from 'vue';
import Icon from './Icon.vue';
import type { PageNavItem } from '../pageNav';

const props = defineProps<{ items: PageNavItem[]; navKey: string }>();

const NAV_STATE_KEY = 'phpdevo.pageNav.expanded';

const active = ref('');
const expanded = ref(true);
try {
  const saved = window.localStorage.getItem(NAV_STATE_KEY);
  if (saved === '0') expanded.value = false;
} catch {
  /* 本地存储不可用时默认展开 */
}
const rootEl = ref<HTMLElement | null>(null);
let scroller: HTMLElement | null = null;

function onScroll() {
  if (!scroller) return;
  const top = scroller.getBoundingClientRect().top + 96;
  let current = props.items[0]?.id ?? '';
  for (const item of props.items) {
    const el = document.getElementById(item.id);
    if (!el) continue;
    if (el.getBoundingClientRect().top <= top) current = item.id;
  }
  active.value = current;
}

function attach() {
  scroller = rootEl.value?.closest('.content') as HTMLElement | null;
  if (scroller) scroller.addEventListener('scroll', onScroll, { passive: true });
  window.requestAnimationFrame(onScroll);
}

function toggle() {
  expanded.value = !expanded.value;
  try {
    window.localStorage.setItem(NAV_STATE_KEY, expanded.value ? '1' : '0');
  } catch {
    /* 忽略存储失败 */
  }
}

function go(item: PageNavItem) {
  active.value = item.id;
  const el = document.getElementById(item.id);
  if (el) el.scrollIntoView({ behavior: 'smooth', block: 'start' });
}

watch(
  () => props.navKey,
  () => {
    active.value = props.items[0]?.id ?? '';
    window.requestAnimationFrame(onScroll);
  },
);

onMounted(() => {
  active.value = props.items[0]?.id ?? '';
  attach();
});

onBeforeUnmount(() => {
  scroller?.removeEventListener('scroll', onScroll);
});
</script>

<template>
  <aside ref="rootEl" class="page-nav-wrap" :class="{ collapsed: !expanded }">
    <nav class="page-nav" aria-label="页面导航">
      <div class="page-nav-head">
        <button
          type="button"
          class="page-nav-toggle"
          :title="expanded ? '收起导航' : '展开导航'"
          :aria-label="expanded ? '收起导航' : '展开导航'"
          :aria-expanded="expanded"
          @click="toggle"
        >
          <Icon :name="expanded ? 'chevron-left' : 'chevron-right'" :size="14" />
        </button>
      </div>
      <div class="page-nav-body">
        <div class="page-nav-list">
          <button
            v-for="item in items"
            :key="item.id"
            type="button"
            class="page-nav-item"
            :class="{ active: active === item.id }"
            :title="item.label"
            @click="go(item)"
          >
            {{ item.label }}
          </button>
        </div>
      </div>
    </nav>
  </aside>
</template>
