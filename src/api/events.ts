// Tauri 事件监听封装（第 7.2 节事件表）
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import type {
  AppErrorPayload,
  BackupProgress,
  ComposerOutput,
  DownloadProgress,
  EngineKind,
  InstallReport,
  MigrateDbProgress,
  Notice,
  ScaffoldOutput,
  ScaffoldProgress,
  ServiceStatus,
} from '../types/models';

export function onServiceStatus(handler: (s: ServiceStatus) => void): Promise<UnlistenFn> {
  return listen<ServiceStatus>('service://status', (e) => handler(e.payload));
}

export function onDownloadProgress(handler: (p: DownloadProgress) => void): Promise<UnlistenFn> {
  return listen<DownloadProgress>('download://progress', (e) => handler(e.payload));
}

export function onRuntimeInstalled(handler: (r: InstallReport) => void): Promise<UnlistenFn> {
  return listen<InstallReport>('runtime://installed', (e) => handler(e.payload));
}

export function onRuntimeError(handler: (e: AppErrorPayload & { id?: string }) => void): Promise<UnlistenFn> {
  return listen<AppErrorPayload & { id?: string }>('runtime://error', (e) => handler(e.payload));
}

export function onEngineChanged(handler: (k: EngineKind) => void): Promise<UnlistenFn> {
  return listen<EngineKind>('engine://changed', (e) => handler(e.payload));
}

export function onAppNotice(handler: (n: Notice) => void): Promise<UnlistenFn> {
  return listen<Notice>('app://notice', (e) => handler(e.payload));
}

export function onComposerOutput(handler: (o: ComposerOutput) => void): Promise<UnlistenFn> {
  return listen<ComposerOutput>('composer://output', (e) => handler(e.payload));
}

export function onMigrateDbProgress(handler: (p: MigrateDbProgress) => void): Promise<UnlistenFn> {
  return listen<MigrateDbProgress>('migrate://db-progress', (e) => handler(e.payload));
}

export function onBackupProgress(handler: (p: BackupProgress) => void): Promise<UnlistenFn> {
  return listen<BackupProgress>('backup://progress', (e) => handler(e.payload));
}

export function onScaffoldProgress(handler: (p: ScaffoldProgress) => void): Promise<UnlistenFn> {
  return listen<ScaffoldProgress>('scaffold://progress', (e) => handler(e.payload));
}

export function onScaffoldOutput(handler: (o: ScaffoldOutput) => void): Promise<UnlistenFn> {
  return listen<ScaffoldOutput>('scaffold://output', (e) => handler(e.payload));
}
