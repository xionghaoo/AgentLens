export interface IndexStorageStats {
  indexBytes: number;
  walBytes: number;
  shmBytes: number;
  totalBytes: number;
  pageSize: number;
  pageCount: number;
  freelistCount: number;
  reclaimableBytes: number;
  journalMode: string;
  availableDiskBytes: number | null;
  scanRecentlyActive: boolean;
}

export interface VacuumIndexResult {
  durationMs: number;
  reclaimedBytes: number;
  userDataPreserved: boolean;
  sourceCount: number;
  sessionCount: number;
  eventCount: number;
  fileCount: number;
  before: IndexStorageStats;
  after: IndexStorageStats;
}

type TauriInvoke = <T>(command: string, args?: Record<string, unknown>) => Promise<T>;

interface TauriIpcWindow {
  __TAURI__?: {
    core?: {
      invoke?: TauriInvoke;
    };
  };
  __TAURI_INTERNALS__?: {
    invoke?: TauriInvoke;
  };
}

const VACUUM_CONFIRMATION_TOKEN = 'CONFIRM_VACUUM';

function readTauriIpcWindow(): TauriIpcWindow {
  return window as Window & TauriIpcWindow;
}

async function invokeMaintenanceCommand<T>(command: string, payload: Record<string, unknown>): Promise<T> {
  const args = { payload };
  const tauriWindow = readTauriIpcWindow();
  if (tauriWindow.__TAURI__?.core?.invoke) {
    return tauriWindow.__TAURI__.core.invoke<T>(command, args);
  }
  if (tauriWindow.__TAURI_INTERNALS__?.invoke) {
    return tauriWindow.__TAURI_INTERNALS__.invoke<T>(command, args);
  }
  throw new Error('未检测到 AgentLens Tauri IPC 桥接');
}

export async function queryIndexStorage(): Promise<IndexStorageStats> {
  return invokeMaintenanceCommand<IndexStorageStats>('query_index_storage', {});
}

export async function vacuumIndex(): Promise<VacuumIndexResult> {
  return invokeMaintenanceCommand<VacuumIndexResult>('vacuum_index', {
    confirmed: true,
    confirmationToken: VACUUM_CONFIRMATION_TOKEN
  });
}
