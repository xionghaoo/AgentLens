import type { AgentLensBridge, SessionTimelineQuery } from '../shared/bridge';
import type {
  AgentType,
  ContextComparisonRequest,
  ExportRequest,
  OptimizationRuleId,
  QueryFilter,
  RegisterSourceRequest,
  PurgeRequest,
  ScanProgressEvent,
  ScanRangeMode,
  SessionListQuery,
  SourceHealthEvent,
  UsageAnalyticsQuery,
  ViewInvalidatedEvent
} from '../shared/types';

interface TauriEventEnvelope<T> {
  payload: T;
}

interface TauriGlobalApi {
  core: {
    invoke: <T>(command: string, args?: Record<string, unknown>) => Promise<T>;
  };
  event: {
    listen: <T>(
      event: string,
      handler: (event: TauriEventEnvelope<T>) => void
    ) => Promise<() => void>;
  };
}

declare global {
  interface Window {
    __TAURI__?: TauriGlobalApi;
    __TAURI_INTERNALS__?: {
      invoke: <T>(command: string, args?: Record<string, unknown>) => Promise<T>;
    };
    agentLens?: AgentLensBridge;
  }
}

function isTauriRuntime(): boolean {
  return typeof window !== 'undefined' && (window.__TAURI__ != null || window.__TAURI_INTERNALS__ != null);
}

async function invokeIpc<T>(cmd: string, payload: unknown = {}): Promise<T> {
  const args = { payload: payload ?? {} };
  if (window.__TAURI__?.core?.invoke) {
    return window.__TAURI__.core.invoke<T>(cmd, args);
  }
  if (window.__TAURI_INTERNALS__?.invoke) {
    return window.__TAURI_INTERNALS__.invoke<T>(cmd, args);
  }
  throw new Error('未检测到 AgentLens Tauri IPC 桥接');
}

function listenEvent<T>(eventName: string, listener: (payload: T) => void): () => void {
  let unlisten: (() => void) | undefined;
  let cancelled = false;
  const attach = async (): Promise<void> => {
    if (!window.__TAURI__?.event?.listen) {
      return;
    }
    const dispose = await window.__TAURI__.event.listen<T>(eventName, (event) => {
      listener(event.payload);
    });
    if (cancelled) {
      dispose();
      return;
    }
    unlisten = dispose;
  };
  void attach();
  return () => {
    cancelled = true;
    if (unlisten) {
      unlisten();
    }
  };
}

function createTauriBridge(): AgentLensBridge {
  return {
    probeSources: (agents?: AgentType[]) => invokeIpc('probe_sources', { agents }),
    pickDirectory: () => invokeIpc('pick_directory', {}),
    registerSource: (req: RegisterSourceRequest) => invokeIpc('register_source', req),
    listSources: () => invokeIpc('list_sources', {}),
    scanSource: (sourceId: string, rebuild = false) => invokeIpc('scan_source', { sourceId, rebuild }),
    setSourcePaused: (sourceId: string, paused: boolean) =>
      invokeIpc('set_source_paused', { sourceId, paused }),
    updateSourceRange: (sourceId: string, scanRangeMode: ScanRangeMode, scanSinceUtc: string | null = null) =>
      invokeIpc('update_source_range', { sourceId, scanRangeMode, scanSinceUtc }),
    removeSource: (sourceId: string) => invokeIpc('remove_source', { sourceId }),
    testReadSource: (sourceId: string) => invokeIpc('test_read_source', { sourceId }),
    controlJob: (jobId: string, action: 'pause' | 'resume' | 'cancel') =>
      invokeIpc('control_job', { jobId, action }),
    queryOverview: (filter: QueryFilter = {}) => invokeIpc('query_overview', { filter }),
    listSessions: (query: SessionListQuery) => invokeIpc('list_sessions', query),
    getSessionTimeline: (sessionId: string, query?: SessionTimelineQuery) =>
      invokeIpc('get_session_timeline', { sessionId, ...(query ?? {}) }),
    readEvidence: (eventId: string, loadPreview = false, previewBytes?: number) =>
      invokeIpc('read_evidence', { eventId, loadPreview, previewBytes }),
    queryUsage: (query: UsageAnalyticsQuery) => invokeIpc('query_usage', query),
    compareContext: (req: ContextComparisonRequest) => invokeIpc('compare_context', req),
    queryToolsAndSkills: (filter: QueryFilter = {}) => invokeIpc('query_tools_and_skills', { filter }),
    updateRuleSetting: (
      ruleId: OptimizationRuleId,
      enabled: boolean,
      thresholdJson?: Record<string, number>
    ) => invokeIpc('update_rule_setting', { ruleId, enabled, thresholdJson }),
    queryDiagnostics: (sourceId?: string) => invokeIpc('query_diagnostics', { sourceId }),
    pickExportPath: (format: 'csv' | 'json', defaultName?: string) =>
      invokeIpc('pick_export_path', { format, defaultName }),
    exportReport: (req: ExportRequest) => invokeIpc('export_report', req),
    exportDiagnosticBundle: (targetFileToken: string) =>
      invokeIpc('export_diagnostic_bundle', { targetFileToken }),
    purgeIndex: (req: PurgeRequest) => invokeIpc('purge_index', req),
    setGlobalPaused: (paused: boolean) => invokeIpc('set_global_paused', { paused }),
    getGlobalPaused: () => invokeIpc('get_global_paused', {}),
    onScanProgress: (listener: (ev: ScanProgressEvent) => void) => listenEvent('scan_progress', listener),
    onSourceHealth: (listener: (ev: SourceHealthEvent) => void) => listenEvent('source_health', listener),
    onViewInvalidated: (listener: (ev: ViewInvalidatedEvent) => void) =>
      listenEvent('view_invalidated', listener)
  };
}

export function listenP1OpenTray(listener: () => void): () => void {
  return listenEvent<unknown>('p1_open_tray', () => {
    listener();
  });
}

export function installTauriBridge(): void {
  if (typeof window === 'undefined') {
    return;
  }
  if (window.agentLens) {
    return;
  }
  if (!isTauriRuntime()) {
    return;
  }
  window.agentLens = createTauriBridge();
}

installTauriBridge();
if (typeof window !== 'undefined' && !window.agentLens) {
  if (document.readyState === 'loading') {
    window.addEventListener('DOMContentLoaded', () => {
      installTauriBridge();
    });
  } else {
    queueMicrotask(() => {
      installTauriBridge();
    });
  }
}
