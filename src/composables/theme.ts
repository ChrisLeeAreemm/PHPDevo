import { ref } from 'vue';

export type ThemeMode = 'system' | 'light' | 'dark';

const STORAGE_KEY = 'phpdevo.theme';
const darkQuery = window.matchMedia('(prefers-color-scheme: dark)');

function loadMode(): ThemeMode {
  try {
    const v = localStorage.getItem(STORAGE_KEY);
    if (v === 'light' || v === 'dark' || v === 'system') return v;
  } catch {
    /* 本地存储不可用时使用跟随系统 */
  }
  return 'system';
}

export const themeMode = ref<ThemeMode>(loadMode());

function resolved(mode: ThemeMode): 'light' | 'dark' {
  if (mode === 'system') return darkQuery.matches ? 'dark' : 'light';
  return mode;
}

export function applyTheme() {
  const theme = resolved(themeMode.value);
  document.documentElement.dataset.theme = theme;
  document.documentElement.style.colorScheme = theme;
}

export function setThemeMode(mode: ThemeMode) {
  themeMode.value = mode;
  try {
    localStorage.setItem(STORAGE_KEY, mode);
  } catch {
    /* ignore */
  }
  applyTheme();
}

export function initTheme() {
  applyTheme();
  darkQuery.addEventListener('change', () => {
    if (themeMode.value === 'system') applyTheme();
  });
}
