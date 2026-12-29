// Tauri IPC 封装：所有系统操作都经 Rust 命令（前端不直接执行任何 shell 命令）
import { invoke } from '@tauri-apps/api/core';
import type {
  ActionResult,
  AppInfo,
  BackupCreateReport,
  BackupInspect,
  BackupList,
  BackupOptions,
  CaStatus,
  CliPhpStatus,
  CliRuntimeChoice,
  ComposerResult,
  ComposerTargetInfo,
  DetectedEnv,
  EngineKind,
  HostsStatus,
  HostsSyncResult,
  ImportOptions,
  ImportOutcome,
  InstallReport,
  InstallTicket,
  LogFile,
  MigrateDbInput,
  MigrateDbReport,
  MigrateSiteInput,
  MigrateSitesReport,
  PhpExtension,
  PhpIniDiff,
  PhpVersion,
  PortDiagnosis,
  PortInfo,
  PrereqReport,
  ProcId,
  ProjectDetection,
  RecoveryReport,
  ReloadReport,
  RestoreReport,
  RuntimeConfigContent,
  RuntimeConfigGroup,
  RuntimeStatus,
  ScaffoldCancelResult,
  ScaffoldPreflight,
  ScaffoldReport,
  ScaffoldRequest,
  ScaffoldTaskSnapshot,
  FrameworkSpec,
  ServiceStatus,
  ServiceTaskResult,
  Settings,
  SettingsPatch,
  Site,
  SiteDeleteOptions,
  SiteDeleteReport,
  SystemResources,
  SiteConfigView,
  SiteInput,
  SitePatch,
  SystemService,
  StorageInfo,
} from '../types/models';

export const api = {
  // app / settings
  appGetInfo: () => invoke<AppInfo>('app_get_info'),
  appOpenDir: (which: 'root' | 'logs' | 'www' | 'config' | 'state') => invoke<void>('app_open_dir', { which }),
  appOpenUrl: (url: string) => invoke<void>('app_open_url', { url }),
  appRevealPath: (path: string) => invoke<void>('app_reveal_path', { path }),
  appClearCache: () => invoke<number>('app_clear_cache'),
  appStorageInfo: () => invoke<StorageInfo>('app_storage_info'),
  prereqCheck: () => invoke<PrereqReport>('prereq_check'),
  recoveryCheck: () => invoke<RecoveryReport | null>('recovery_check'),
  settingsGet: () => invoke<Settings>('settings_get'),
  settingsUpdate: (patch: SettingsPatch) => invoke<Settings>('settings_update', { patch }),
  servicesStartAll: () => invoke<ServiceStatus[]>('services_start_all'),
  servicesStopAll: () => invoke<ServiceStatus[]>('services_stop_all'),
  vcredistSetup: () => invoke<ActionResult>('vcredist_setup'),
  appAutostartGet: () => invoke<boolean>('app_autostart_get'),
  appAutostartSet: (enabled: boolean) => invoke<boolean>('app_autostart_set', { enabled }),

  // ssl / local root ca
  sslCaStatus: () => invoke<CaStatus>('ssl_ca_status'),
  sslCaTrust: () => invoke<CaStatus>('ssl_ca_trust'),
  sslCaUntrust: () => invoke<CaStatus>('ssl_ca_untrust'),

  // runtime
  runtimeList: () => invoke<RuntimeStatus[]>('runtime_list'),
  runtimeInstall: (id: string, version: string | null = null) =>
    invoke<InstallTicket>('runtime_install', { id, version }),
  runtimeUninstall: (id: string, version: string | null = null) =>
    invoke<void>('runtime_uninstall', { id, version }),
  runtimeCancelInstall: (id: string, version: string | null = null) =>
    invoke<boolean>('runtime_cancel_install', { id, version }),
  runtimeImportLocal: (id: string, archive_path: string, version: string | null = null) =>
    invoke<InstallReport>('runtime_import_local', { id, archive_path, version }),
  runtimeConfigCatalog: () => invoke<RuntimeConfigGroup[]>('runtime_config_catalog'),
  runtimeConfigRead: (id: string, version: string, file: string) =>
    invoke<RuntimeConfigContent>('runtime_config_read', { id, version, file }),
  runtimeConfigSave: (id: string, version: string, file: string, content: string) =>
    invoke<RuntimeConfigContent>('runtime_config_save', { id, version, file, content }),
  runtimeConfigReset: (id: string, version: string, file: string) =>
    invoke<RuntimeConfigContent>('runtime_config_reset', { id, version, file }),

  // service / engine / service mode / db
  serviceList: () => invoke<ServiceStatus[]>('service_list'),
  serviceStart: (id: ProcId) => invoke<ServiceStatus>('service_start', { id }),
  serviceStop: (id: ProcId) => invoke<ServiceStatus>('service_stop', { id }),
  serviceRestart: (id: ProcId) => invoke<ServiceStatus>('service_restart', { id }),
  engineGet: () => invoke<EngineKind>('engine_get'),
  engineSet: (kind: EngineKind) => invoke<EngineKind>('engine_set', { kind }),
  engineReload: () => invoke<ReloadReport>('engine_reload'),
  serviceModeInstall: (kind: string) => invoke<ServiceTaskResult>('service_mode_install', { kind }),
  serviceModeUninstall: (kind: string) => invoke<ServiceTaskResult>('service_mode_uninstall', { kind }),
  serviceModeStatus: () => invoke<SystemService[]>('service_mode_status'),
  dbCreateDatabase: (engine: 'mysql' | 'mariadb', name: string) =>
    invoke<void>('db_create_database', { engine, name }),

  // site / php
  siteList: () => invoke<Site[]>('site_list'),
  siteGet: (id: string) => invoke<Site>('site_get', { id }),
  siteCreate: (input: SiteInput) => invoke<Site>('site_create', { input }),
  siteUpdate: (id: string, patch: SitePatch) => invoke<Site>('site_update', { id, patch }),
  siteDelete: (id: string) => invoke<void>('site_delete', { id }),
  siteDeleteWithOptions: (id: string, options: SiteDeleteOptions) =>
    invoke<SiteDeleteReport>('site_delete_with_options', { id, options }),
  siteOpenUrl: (id: string) => invoke<void>('site_open_url', { id }),
  siteGetConfig: (id: string) => invoke<SiteConfigView>('site_get_config', { id }),
  siteLogs: (id: string) => invoke<LogFile[]>('site_logs', { id }),
  rewriteTemplate: (preset: string, engine: EngineKind | null = null) =>
    invoke<string>('rewrite_template', { preset, engine }),
  phpListVersions: () => invoke<PhpVersion[]>('php_list_versions'),
  phpSetSiteVersion: (site_id: string, version: string) =>
    invoke<Site>('php_set_site_version', { site_id, version }),
  phpToggleExtension: (version: string, ext: string, enable: boolean) =>
    invoke<PhpIniDiff>('php_toggle_extension', { version, ext, enable }),
  phpExtensionCatalog: (version: string) =>
    invoke<PhpExtension[]>('php_extension_catalog', { version }),
  phpExtensionInstall: (version: string, ext: string) =>
    invoke<PhpIniDiff>('php_extension_install', { version, ext }),
  phpExtensionPeclInstall: (version: string, ext: string, package_version?: string | null) =>
    invoke<PhpIniDiff>('php_extension_pecl_install', {
      version,
      ext,
      package_version: package_version ?? null,
    }),

  // cli php / system resources
  cliPhpStatus: () => invoke<CliPhpStatus>('cli_php_status'),
  cliPhpSet: (version: string) => invoke<CliPhpStatus>('cli_php_set', { version }),
  cliPhpPathSet: (enabled: boolean) => invoke<CliPhpStatus>('cli_php_path_set', { enabled }),
  cliOpenTerminal: (shell: 'ps' | 'cmd') =>
    invoke<void>('cli_open_terminal', { shell }),
  systemResources: () => invoke<SystemResources>('system_resources'),

  // hosts
  hostsStatus: () => invoke<HostsStatus>('hosts_status'),
  hostsSync: () => invoke<HostsSyncResult>('hosts_sync'),
  hostsOpenEditor: () => invoke<ActionResult>('hosts_open_editor'),

  // ports
  portsScan: () => invoke<PortInfo[]>('ports_scan'),
  portsCheckRequired: (components: string[]) =>
    invoke<PortDiagnosis[]>('ports_check_required', { components }),

  // logs
  logList: () => invoke<LogFile[]>('log_list'),
  logTail: (path: string, max_bytes: number) => invoke<string>('log_tail', { path, max_bytes }),
  logClear: (path: string) => invoke<void>('log_clear', { path }),

  // project
  projectDetect: (path: string) => invoke<ProjectDetection>('project_detect', { path }),
  projectImport: (path: string, options: ImportOptions) =>
    invoke<ImportOutcome>('project_import', { path, options }),

  // composer
  composerRun: (site_id: string, args: string[]) =>
    invoke<ComposerResult>('composer_run', { site_id, args }),
  composerRunInDir: (dir: string, args: string[]) =>
    invoke<ComposerResult>('composer_run_in_dir', { dir, args }),
  composerTargetInfo: (site_id: string | null, dir: string | null) =>
    invoke<ComposerTargetInfo>('composer_target_info', { site_id, dir }),
  composerInstall: () => invoke<InstallTicket>('composer_install'),

  // scaffold（B6 一键创建框架项目）
  scaffoldCatalog: () => invoke<FrameworkSpec[]>('scaffold_catalog'),
  scaffoldPreflight: (request: ScaffoldRequest) =>
    invoke<ScaffoldPreflight>('scaffold_preflight', { request }),
  scaffoldCreate: (request: ScaffoldRequest) =>
    invoke<ScaffoldReport>('scaffold_create', { request }),
  scaffoldCancel: (task_id: string) => invoke<ScaffoldCancelResult>('scaffold_cancel', { task_id }),
  scaffoldTask: () => invoke<ScaffoldTaskSnapshot | null>('scaffold_task'),

  // backup（B3 一键备份 / 恢复）
  backupList: () => invoke<BackupList>('backup_list'),
  backupCreate: (options: BackupOptions) => invoke<BackupCreateReport>('backup_create', { options }),
  backupInspect: (path: string) => invoke<BackupInspect>('backup_inspect', { path }),
  backupRestore: (path: string, restore_databases: boolean) =>
    invoke<RestoreReport>('backup_restore', { path, restore_databases }),
  backupDelete: (path: string) => invoke<void>('backup_delete', { path }),

  // migrate（从 phpStudy / XAMPP / Wamp / Laragon / 宝塔 等导入）
  migrateScan: (extra_roots?: string[]) =>
    invoke<DetectedEnv[]>('migrate_scan', { extra_roots: extra_roots ?? null }),
  migrateProbeDb: (client_exe: string, port: number, user: string, password: string) =>
    invoke<string[]>('migrate_probe_db', { client_exe, port, user, password }),
  migrateImportSites: (sites: MigrateSiteInput[]) =>
    invoke<MigrateSitesReport>('migrate_import_sites', { sites }),
  migrateImportDatabases: (input: MigrateDbInput) =>
    invoke<MigrateDbReport>('migrate_import_databases', { input }),
  migrateCancel: () => invoke<void>('migrate_cancel'),
};
