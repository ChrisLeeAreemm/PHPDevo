// 与 Rust serde 结构一一对应的前端类型定义（src-tauri/src/models.rs 等）

export type EngineKind = 'nginx' | 'apache';

export type ProcId =
  | 'engine'
  | { php_fcg: string }
  | 'mysql'
  | 'mariadb'
  | 'redis'
  | { cli: string }
  | { composer: string };

export function phpFcgId(version: string): ProcId {
  return { php_fcg: version };
}
export function cliId(siteId: string): ProcId {
  return { cli: siteId };
}
export function procKey(id: ProcId): string {
  if (typeof id === 'string') return id;
  if ('php_fcg' in id) return `php_fcg.${id.php_fcg}`;
  if ('cli' in id) return `cli.${id.cli}`;
  return `composer.${id.composer}`;
}

export interface PathsInfo {
  root: string;
  runtime: string;
  servers: string;
  config: string;
  data: string;
  logs: string;
  cache: string;
  state: string;
}

export interface AutoStartSettings {
  mysql: boolean;
  mariadb: boolean;
  redis: boolean;
  cli_projects: boolean;
}

export interface Settings {
  default_php: string;
  engine: EngineKind;
  engine_http_port: number;
  engine_https_port: number;
  mysql_port: number;
  mariadb_port: number;
  redis_port: number;
  auto_start: AutoStartSettings;
  hosts_auto_sync: boolean;
  close_to_tray: boolean;
  php_fcgi_children: string;
  php_ini_overrides: Record<string, string>;
  php_extensions: Record<string, Record<string, boolean>>;
  db_root_password: string;
  cli_php_version: string;
  /** 自定义下载源：key = `<runtime_id>:<version>`，value = 完整 https 地址 */
  download_sources: Record<string, string>;
}

export type SettingsPatch = Partial<Omit<Settings, 'php_extensions'>>;

export interface AppInfo {
  name: string;
  version: string;
  exe: string;
  paths: PathsInfo;
  mode: 'appdata' | 'install' | 'portable' | 'custom' | string;
  os_build: number;
  vcredist: string | null;
  wsl2: boolean;
  elevated: boolean;
  settings: Settings;
}

export interface PrereqReport {
  os_ok: boolean;
  vcredist_ok: boolean;
  vcredist_version: string | null;
  os_build: number;
}

export interface RuntimeStatus {
  id: string;
  version: string;
  display_version: string;
  installed: boolean;
  installing: boolean;
  installed_at: string | null;
  target: string;
  kind: string;
  group: string;
  description: string;
  /** 当前生效的下载源地址（自定义优先，否则为内置清单地址） */
  download_url: string;
  /** 是否使用了自定义下载源 */
  download_customized: boolean;
}

export interface StorageInfo {
  cache_dir: string;
  download_bytes: number;
  download_files: number;
}

export interface CaStatus {
  exists: boolean;
  trusted: boolean;
  cert_path: string;
  thumbprint: string;
  https_sites: number;
}

export interface RuntimeConfigFile {
  id: string;
  title: string;
  path: string;
  exists: boolean;
  customized: boolean;
  size: number;
}

export interface RuntimeConfigGroup {
  runtime_id: string;
  runtime_label: string;
  version: string;
  display_version: string;
  category: string;
  files: RuntimeConfigFile[];
}

export interface RuntimeConfigContent {
  path: string;
  content: string;
  customized: boolean;
}

export interface InstallTicket {
  ticket: string;
}

export interface InstallReport {
  id: string;
  version: string;
  path: string;
  sha256: string;
}

export interface ServiceStatus {
  id: ProcId;
  state: 'running' | 'stopped' | 'exited' | 'stopping' | 'starting' | string;
  pid: number | null;
  exit_code: number | null;
  started_at: string | null;
  log_id: string;
  label: string;
}

export interface ReloadReport {
  checked: boolean;
  ok: boolean;
  output: string;
}

export interface PhpVersion {
  version: string;
  installed: boolean;
  port: number;
  running: boolean;
  extensions: Record<string, boolean>;
  ini_path: string;
}

export interface PhpExtension {
  name: string;
  title: string;
  description: string;
  zend: boolean;
  recommended: boolean;
  bundled: boolean;
  installed: boolean;
  enabled: boolean;
  downloadable: boolean;
  version: string | null;
  size: number | null;
}

export interface CliPhpStatus {
  selected: string;
  effective: string | null;
  effective_display: string | null;
  installed: string[];
  bin_dir: string;
  shim_ready: boolean;
  path_enabled: boolean;
}

export interface DiskInfo {
  mount: string;
  total: number;
  used: number;
  free: number;
}

export interface SystemResources {
  cpu_usage: number;
  cpu_name: string;
  memory_total: number;
  memory_used: number;
  disks: DiskInfo[];
  gpus: string[];
}

export interface PhpIniDiff {
  version: string;
  ext: string;
  enabled: boolean;
  added: string[];
  removed: string[];
  path: string;
  note: string | null;
}

export interface HostsEntry {
  ip: string;
  host: string;
}

export interface HostsStatus {
  writable: boolean;
  /** 当前进程是否已以管理员身份运行 */
  elevated: boolean;
  /** 正占用 hosts 的外部进程名（可能存在多个；无法探测时为空） */
  locked_by: string[];
  managed_entries: HostsEntry[];
  /** 待写入：期望中有、标记块缺失（仅新增差异） */
  pending_entries: HostsEntry[];
  /** 待移除：标记块中有、期望已不存在（删除站点 / 修改域名后的旧域名） */
  obsolete_entries: HostsEntry[];
  hosts_path: string;
}

export interface HostsSyncResult {
  ok: boolean;
  written: number;
  backup_path: string;
}

export interface LogFile {
  id: string;
  path: string;
  size: number;
  modified_at: string | null;
}

export type CliRuntimeChoice = 'auto' | 'php_cli';

export interface ProjectDetection {
  path: string;
  framework: 'webman' | 'unknown' | string;
  driver: 'workerman' | 'unknown' | string;
  php_constraint: string | null;
  port: number;
  has_windows_launcher: boolean;
  launch_script: string;
  workerman_version: string | null;
  warnings: string[];
  suggested_runtime: CliRuntimeChoice | null;
  fallback_hint: string | null;
  required_php: string | null;
}

export interface ImportOptions {
  runtime: CliRuntimeChoice;
}

export interface ImportOutcome {
  site: Site | null;
  need_install: string | null;
  fallback_hint: string | null;
  warnings: string[];
  detection: ProjectDetection;
}

export interface ComposerResult {
  code: number;
  output_tail: string;
}

export interface ComposerOutput {
  site_id: string;
  stream: 'out' | 'err' | string;
  line: string;
}

export interface DownloadProgress {
  id: string;
  received: number;
  total: number | null;
  phase: 'download' | 'verify' | 'extract' | string;
}

export interface Notice {
  level: 'info' | 'warn' | 'error' | 'success' | string;
  title: string;
  message: string;
  action: string | null;
}

export interface SystemService {
  name: string;
  kind: 'nginx' | 'apache' | 'mysql' | 'mariadb' | string;
  installed: boolean;
  state: string;
}

export interface ServiceTaskResult {
  ok: boolean;
  message: string;
  output: string;
}

export interface RecoveryReport {
  detected_at: string;
  procs: string[];
  message: string;
}

export interface ActionResult {
  ok: boolean;
  message: string;
}

export type SiteKind = 'php' | 'static' | 'webman';
export type AddressMode = 'hosts' | 'port';

export interface CliProjectMeta {
  framework: string;
  driver: string;
  runtime: CliRuntimeChoice;
  port: number;
  start_script: string;
  php_version: string | null;
}

export interface Site {
  id: string;
  kind: SiteKind;
  name: string;
  /** 站点分组（留空为未分组） */
  group?: string;
  root: string;
  hosts: string[];
  php_version: string | null;
  listen_port: number;
  address_mode: AddressMode;
  cli: CliProjectMeta | null;
  enabled: boolean;
  https_enabled?: boolean;
  force_https?: boolean;
  rewrite_preset?: string | null;
  rewrite_custom?: string;
  error_log?: boolean;
  access_log?: boolean;
  log_daily?: boolean;
  page_cache?: boolean;
  gzip?: boolean;
  autoindex?: boolean;
  created_at: string;
  updated_at: string;
}

export interface SiteInput {
  id?: string | null;
  name: string;
  group?: string | null;
  root?: string | null;
  hosts?: string[] | null;
  kind: SiteKind;
  php_version?: string | null;
  address_mode?: AddressMode | null;
  listen_port?: number | null;
  enabled?: boolean | null;
  https_enabled?: boolean;
  force_https?: boolean;
  rewrite_preset?: string | null;
  rewrite_custom?: string;
  error_log?: boolean;
  access_log?: boolean;
  log_daily?: boolean;
  page_cache?: boolean;
  gzip?: boolean;
  autoindex?: boolean;
}

export interface SitePatch {
  name?: string;
  group?: string;
  root?: string;
  hosts?: string[];
  php_version?: string;
  address_mode?: AddressMode;
  listen_port?: number;
  enabled?: boolean;
  https_enabled?: boolean;
  force_https?: boolean;
  kind?: SiteKind;
  rewrite_preset?: string;
  rewrite_custom?: string;
  error_log?: boolean;
  access_log?: boolean;
  log_daily?: boolean;
  page_cache?: boolean;
  gzip?: boolean;
  autoindex?: boolean;
}

export interface SiteConfigView {
  engine: 'nginx' | 'apache' | string;
  path: string;
  content: string;
  exists: boolean;
}

export interface PortOwner {
  pid: number;
  process_name: string;
  image_path: string | null;
  managed: boolean;
}

export interface PortInfo {
  port: number;
  family: number;
  local_addr: string;
  state: string;
  owner: PortOwner;
}

export interface PortDiagnosis {
  port: number;
  component: string;
  owner: PortOwner;
  kind: 'managed' | 'in_use' | 'engine_conflict' | string;
  excluded: boolean;
  message: string;
}

export interface AppErrorPayload {
  code: string;
  message: string;
  detail?: string | null;
}

export function errCode(e: unknown): string {
  if (e && typeof e === 'object' && 'code' in e) return String((e as AppErrorPayload).code);
  return '';
}

export function errText(e: unknown): string {
  if (e && typeof e === 'object' && 'message' in e) return String((e as AppErrorPayload).message);
  return String(e);
}

export const PHP_VERSIONS = [
  '5.6',
  '7.0',
  '7.1',
  '7.2',
  '7.3',
  '7.4',
  '8.1',
  '8.2',
  '8.3',
  '8.4',
  '8.5',
  '8.6',
] as const;

export const PHP_FCGI_PORTS: Record<string, number> = {
  '5.6': 9056,
  '7.0': 9070,
  '7.1': 9071,
  '7.2': 9072,
  '7.3': 9073,
  '7.4': 9074,
  '8.1': 9081,
  '8.2': 9082,
  '8.3': 9083,
  '8.4': 9084,
  '8.5': 9085,
  '8.6': 9086,
};

export const SITE_KIND_LABELS: Record<SiteKind, string> = {
  php: 'PHP',
  static: '静态',
  webman: 'CLI 项目',
};

export const RUNTIME_LABELS: Record<string, string> = {
  php: 'PHP',
  nginx: 'Nginx',
  apache: 'Apache',
  mysql: 'MySQL',
  mariadb: 'MariaDB',
  redis: 'Redis',
  composer: 'Composer',
  phpmyadmin: 'phpMyAdmin',
  nssm: 'NSSM',
  vcredist: 'VC++ 运行库',
};

export function formatBytes(n: number): string {
  if (!Number.isFinite(n) || n < 0) return '-';
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  if (n < 1024 * 1024 * 1024) return `${(n / 1024 / 1024).toFixed(1)} MB`;
  return `${(n / 1024 / 1024 / 1024).toFixed(2)} GB`;
}

export function siteUrl(site: Site, httpsPort = 443): string {
  if (site.kind === 'webman') {
    const port = site.cli?.port ?? site.listen_port;
    return `http://127.0.0.1:${port}/`;
  }
  const scheme = site.https_enabled ? 'https' : 'http';
  if (site.address_mode === 'port') return `${scheme}://127.0.0.1:${site.listen_port}/`;
  const host = site.hosts[0] ?? `${site.id}.test`;
  const port = site.https_enabled ? httpsPort : site.listen_port;
  const defaultPort = site.https_enabled ? 443 : 80;
  return port === defaultPort ? `${scheme}://${host}/` : `${scheme}://${host}:${port}/`;
}

// ---- 迁移助手（从 phpStudy / XAMPP / Wamp / Laragon / 宝塔 等导入） ----
export interface DetectedSite {
  name: string;
  root: string;
  domains: string[];
  port: number;
  php_version: string | null;
  rewrite_preset: string;
  rewrite_custom: string;
  https: boolean;
  kind: 'php' | 'static' | string;
  source: string;
  exists: boolean;
  conflict: string | null;
  warnings: string[];
}

export interface DetectedDbServer {
  engine: 'mysql' | 'mariadb' | string;
  port: number;
  client_exe: string;
  dump_exe: string;
  reachable: boolean;
  used_password: string | null;
  databases: string[];
  error: string | null;
}

export interface DetectedEnv {
  id: string;
  label: string;
  root: string;
  sites: DetectedSite[];
  db_servers: DetectedDbServer[];
  php_versions: string[];
  warnings: string[];
}

export interface MigrateSiteInput {
  name: string;
  root: string;
  domains: string[];
  port: number | null;
  php_version: string | null;
  rewrite_preset: string;
  rewrite_custom: string;
  https: boolean;
  kind: string;
}

export interface MigrateSkip {
  name: string;
  reason: string;
}

export interface MigrateSitesReport {
  created: Site[];
  skipped: MigrateSkip[];
  need_install: string[];
  warnings: string[];
}

export interface MigrateDbInput {
  client_exe: string;
  dump_exe: string;
  port: number;
  user: string;
  password: string;
  databases: string[];
  target: string;
  overwrite: boolean;
}

export interface DbImportItem {
  name: string;
  status: 'imported' | 'skipped' | 'failed' | string;
  message: string;
}

export interface MigrateDbReport {
  target: string;
  started: boolean;
  results: DbImportItem[];
  /** 端口冲突改用临时端口等说明 */
  note: string | null;
}

/** 数据库迁移进度事件（migrate://db-progress） */
export interface MigrateDbProgress {
  index: number;
  total: number;
  db: string;
  stage:
    | 'preparing'
    | 'transferring'
    | 'exporting'
    | 'importing'
    | 'imported'
    | 'skipped'
    | 'failed'
    | string;
  message: string;
  port: number;
  /** 已传输字节数（流式迁移） */
  bytes_done: number;
  /** 预计总字节数（0 表示未知） */
  bytes_total: number;
  /** 最近瞬时速率（字节/秒） */
  rate_bps: number;
}
