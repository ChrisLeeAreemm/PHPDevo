// 设置页预设档位（下拉选项只显示中文说明，不显示英文档位名）：端口 / 自启项 / php-cgi-spawner 子进程数。
// custom = 自定义（展开逐项输入 / 勾选）。
import type { AutoStartSettings } from './types/models';

export interface PortPreset {
  id: string;
  label: string;
  ports: {
    engine_http_port: number;
    engine_https_port: number;
    mysql_port: number;
    mariadb_port: number;
    redis_port: number;
  };
}

export const PORT_PRESETS: PortPreset[] = [
  {
    id: 'standard',
    label: '标准端口（HTTP 80 / HTTPS 443 / MySQL 3306 / MariaDB 3307 / Redis 6379）',
    ports: {
      engine_http_port: 80,
      engine_https_port: 443,
      mysql_port: 3306,
      mariadb_port: 3307,
      redis_port: 6379,
    },
  },
];

export interface AutoStartPreset {
  id: string;
  label: string;
  value: AutoStartSettings;
}

export const AUTOSTART_PRESETS: AutoStartPreset[] = [
  {
    id: 'all',
    label: '全部自启（MySQL + MariaDB + Redis + CLI 项目）',
    value: { mysql: true, mariadb: true, redis: true, cli_projects: true },
  },
  {
    id: 'web',
    label: '仅 Web（MySQL / MariaDB / Redis / CLI 项目手动启动）',
    value: { mysql: false, mariadb: false, redis: false, cli_projects: false },
  },
];

export interface SpawnerPreset {
  id: string;
  label: string;
  value: string;
}

export const SPAWNER_PRESETS: SpawnerPreset[] = [
  { id: 'low', label: '低占用（2+8）', value: '2+8' },
  { id: 'default', label: '默认（4+16）', value: '4+16' },
  { id: 'high', label: '高并发（8+32）', value: '8+32' },
];

