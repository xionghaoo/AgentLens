import type {
  AgentType,
  ContextComparisonRequest,
  ContextComparisonResponse,
  DiagnosticBundleResult,
  DiagnosticsSummary,
  EvidenceDetailResponse,
  ExportRequest,
  ExportResult,
  OptimizationRuleId,
  OverviewResponse,
  PaginatedResult,
  ProbeCandidate,
  PurgeRequest,
  PurgeResult,
  QueryFilter,
  RegisterSourceRequest,
  RegisterSourceResult,
  RuleSetting,
  ScanProgressEvent,
  ScanRangeMode,
  SessionListItem,
  SessionListQuery,
  SessionTimelineResponse,
  SourceHealthEvent,
  SourceRecord,
  ToolsAndSkillsResponse,
  UsageAnalyticsQuery,
  UsageAnalyticsResponse,
  ViewInvalidatedEvent
} from './types';

export interface PickDirectoryResult {
  cancelled: boolean;
  authToken?: string;
  displayAlias?: string;
}

export interface PickExportPathResult {
  cancelled: boolean;
  targetFileToken?: string;
  displayName?: string;
}

export interface SessionTimelineQuery {
  page?: number;
  pageSize?: number;
  comparableRequestsOnly?: boolean;
  includeComparableRequests?: boolean;
  locateEventId?: string | null;
}

export interface AgentLensBridge {
  probeSources(agents?: AgentType[]): Promise<ProbeCandidate[]>;
  pickDirectory(): Promise<PickDirectoryResult>;
  registerSource(req: RegisterSourceRequest): Promise<RegisterSourceResult>;
  listSources(): Promise<SourceRecord[]>;
  scanSource(sourceId: string, rebuild?: boolean): Promise<{ jobId: string }>;
  setSourcePaused(sourceId: string, paused: boolean): Promise<SourceRecord>;
  updateSourceRange(sourceId: string, scanRangeMode: ScanRangeMode, scanSinceUtc?: string | null): Promise<SourceRecord>;
  removeSource(sourceId: string): Promise<{ removed: boolean; sourceFilesUntouched: true }>;
  testReadSource(sourceId: string): Promise<{
    sourceId: string;
    exists: boolean;
    readableFiles: number;
    sampleFileAliases: string[];
    error: string | null;
  }>;
  controlJob(jobId: string, action: 'pause' | 'resume' | 'cancel'): Promise<boolean>;
  queryOverview(filter?: QueryFilter): Promise<OverviewResponse>;
  listSessions(query: SessionListQuery): Promise<PaginatedResult<SessionListItem>>;
  getSessionTimeline(sessionId: string, query?: SessionTimelineQuery): Promise<SessionTimelineResponse>;
  readEvidence(eventId: string, loadPreview?: boolean, previewBytes?: number): Promise<EvidenceDetailResponse>;
  queryUsage(query: UsageAnalyticsQuery): Promise<UsageAnalyticsResponse>;
  compareContext(req: ContextComparisonRequest): Promise<ContextComparisonResponse>;
  queryToolsAndSkills(filter?: QueryFilter): Promise<ToolsAndSkillsResponse>;
  updateRuleSetting(
    ruleId: OptimizationRuleId,
    enabled: boolean,
    thresholdJson?: Record<string, number>
  ): Promise<RuleSetting[]>;
  queryDiagnostics(sourceId?: string): Promise<DiagnosticsSummary>;
  pickExportPath(format: 'csv' | 'json', defaultName?: string): Promise<PickExportPathResult>;
  exportReport(req: ExportRequest): Promise<ExportResult>;
  exportDiagnosticBundle(targetFileToken: string): Promise<DiagnosticBundleResult>;
  purgeIndex(req: PurgeRequest): Promise<PurgeResult>;
  setGlobalPaused(paused: boolean): Promise<{ paused: boolean }>;
  getGlobalPaused(): Promise<{ paused: boolean }>;
  onScanProgress(listener: (ev: ScanProgressEvent) => void): () => void;
  onSourceHealth(listener: (ev: SourceHealthEvent) => void): () => void;
  onViewInvalidated(listener: (ev: ViewInvalidatedEvent) => void): () => void;
}
