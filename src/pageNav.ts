// 页面内二级导航（显示在左侧主菜单与内容之间），用于快速定位到页面内的各个功能区块。
export interface PageNavItem {
  id: string;
  label: string;
}

const DASHBOARD_NAV: PageNavItem[] = [
  { id: 'sec-quick', label: '启动与命令行' },
  { id: 'sec-kit', label: '套件' },
  { id: 'sec-tools', label: '数据库与入口' },
  { id: 'sec-res', label: '系统资源' },
];

const SETTINGS_NAV: PageNavItem[] = [
  { id: 'sec-appearance', label: '外观' },
  { id: 'sec-data', label: '数据目录与运行环境' },
  { id: 'sec-composer', label: 'Composer 镜像源' },
  { id: 'sec-storage', label: '存储与缓存' },
  { id: 'sec-ports', label: '端口设置' },
  { id: 'sec-startup', label: '启动与性能' },
  { id: 'sec-tray', label: '托盘与开机启动' },
  { id: 'sec-php', label: 'PHP 参数' },
  { id: 'sec-hosts', label: 'hosts 管理' },
  { id: 'sec-ssl', label: '本地 HTTPS 证书' },
  { id: 'sec-services', label: '开机自启服务' },
  { id: 'sec-update', label: '软件更新' },
  { id: 'sec-about', label: '关于' },
];

export function pageNavFor(path: string): PageNavItem[] {
  if (path === '/') return DASHBOARD_NAV;
  if (path === '/settings') return SETTINGS_NAV;
  return [];
}
