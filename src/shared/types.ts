export type AgentType = 'codex' | 'cursor' | 'antigravity';

export type CapabilityState = 'available' | 'partial' | 'needs_config' | 'unavailable';

export type MetricQuality = 'reported' | 'derived' | 'estimated' | 'unknown';

export type LinkLevel = 'exact' | 'inferred' | 'unlinked';

export type TimeBasis = 'source' | 'file_mtime' | 'observed' | 'missing';

export type UsageScope = 'request' | 'turn' | 'thread' | 'step' | 'checkpoint' | 'snapshot' | 'billing';

export type UsageMode = 'delta' | 'cumulative' | 'raw' | 'unknown';

export type InputSemantics =
  | 'includes_cache'
  | 'excludes_cache'
  | 'separate_fields'
  | 'unknown';

export type SourceState = 'active' | 'paused' | 'error' | 'offline';

export type ScanRangeMode = 'last_30_days' | 'all' | 'since_date';

export type EventKind =
  | 'session_meta'
  | 'turn_start'
  | 'turn_end'
  | 'user_message'
  | 'assistant_message'
  | 'system_message'
  | 'planner_response'
  | 'generic_step'
  | 'error_message'
  | 'checkpoint'
  | 'usage_reported'
  | 'usage_snapshot'
  | 'tool_call'
  | 'tool_result'
  | 'tool_definitions'
  | 'compaction'
  | 'cancellation'
  | 'skill_catalog'
  | 'skill_read'
  | 'file_read'
  | 'other';

export type ContextCategory =
  | 'base_instructions'
  | 'app_environment'
  | 'permissions'
  | 'tool_definitions'
  | 'deferred_tool_catalog'
  | 'skill_catalog'
  | 'skill_body'
  | 'user_input'
  | 'history_reply'
  | 'tool_output';

export type IssueCode =
  | 'PARSE_ERROR'
  | 'SCHEMA_CHANGED'
  | 'PARTIAL_LINE'
  | 'LINE_TOO_LONG'
  | 'DUPLICATE_RECORD'
  | 'UNLINKED_TOOL_CALL'
  | 'PERMISSION_DENIED'
  | 'MISSING_TIMESTAMP'
  | 'USAGE_CONFLICT'
  | 'INTEGER_OVERFLOW'
  | 'FILE_REPLACED'
  | 'FILE_TRUNCATED'
  | 'QUEUE_OVERFLOW'
  | 'SYMLINK_BLOCKED'
  | 'SOURCE_DENIED'
  | 'DISK_FULL';

export type OptimizationRuleId =
  | 'repeated_read'
  | 'large_output'
  | 'tool_retry'
  | 'low_usage_skill';

export interface AppError {
  code: string;
  message: string;
  retryable: boolean;
  diagnosticId?: string;
}

export interface MetricValue {
  value: number | null;
  decimal?: string | null;
  quality: MetricQuality;
  reason?: string;
}

export interface EventLocator {
  fileId: string;
  fileAlias?: string;
  generation: number;
  offset: number;
  byteLength: number;
  ordinal: number;
}

export interface UsageMetrics {
  input: MetricValue;
  cacheRead: MetricValue;
  cacheWrite: MetricValue;
  uncached: MetricValue;
  output: MetricValue;
  reasoning: MetricValue;
  totalInput: MetricValue;
  contextWindow?: MetricValue;
}

export interface CapabilitiesMatrix {
  historyAndIncremental: CapabilityState;
  turnsAndRequests: CapabilityState;
  usageMetrics: CapabilityState;
  toolsAndMcp: CapabilityState;
  contextWindow: CapabilityState;
  skillsAndFiles: CapabilityState;
  notes: string[];
}

export interface ProbeCandidate {
  agent: AgentType;
  variant: string;
  rootAlias: string;
  displayPath: string;
  exists: boolean;
  isDirectory: boolean;
  matchedFileCount: number | null;
  latestMtimeUtc: string | null;
  capabilitySummary: CapabilityState;
  capabilities: CapabilitiesMatrix;
  probeToken: string;
  note: string;
}

export interface SourceRecord {
  id: string;
  agent: AgentType;
  rootAlias: string;
  adapterVersion: string;
  capabilities: CapabilitiesMatrix;
  state: SourceState;
  scanRangeMode: ScanRangeMode;
  scanSinceUtc: string | null;
  lastScanUtc: string | null;
  lastSuccessUtc: string | null;
  lastError: string | null;
  fileCount: number;
  eventCount: number;
  sessionCount: number;
  issueCount: number;
  rebuildRecommended?: boolean;
  rebuildReason?: string | null;
}

export interface RegisterSourceRequest {
  authToken: string;
  agent: AgentType;
  scanRangeMode?: ScanRangeMode;
  scanSinceUtc?: string | null;
  rootAlias?: string;
}

export interface RegisterSourceResult {
  source: SourceRecord;
  jobId: string;
}

export interface ScanProgressEvent {
  jobId: string;
  sourceId: string;
  status: 'queued' | 'running' | 'paused' | 'completed' | 'cancelled' | 'error';
  scannedFiles: number;
  totalFiles: number;
  bytesRead: number;
  eventsIngested: number;
  errorCount: number;
  currentFileAlias?: string;
  message?: string;
}

export interface SourceHealthEvent {
  sourceId: string;
  state: SourceState;
  lastSuccessUtc: string | null;
  lastError: string | null;
  issueCount: number;
}

export interface ViewInvalidatedEvent {
  views: Array<'overview' | 'sessions' | 'usage' | 'context' | 'tools' | 'diagnostics' | 'sources'>;
  sourceId?: string;
  sessionIds?: string[];
}

export interface QueryFilter {
  agent?: AgentType | 'all';
  sourceId?: string | 'all';
  projectKey?: string | 'all';
  model?: string | 'all';
  status?: string | 'all';
  startUtc?: string | null;
  endUtc?: string | null;
  timezone?: string;
  includeUndated?: boolean;
  undatedOnly?: boolean;
  search?: string;
}

export interface SourceOverviewSlice {
  sourceId: string;
  agent: AgentType;
  rootAlias: string;
  state: SourceState;
  sessionCount: number;
  confirmedRequests: number | null;
  turnsCount: number;
  verifiedUsageRequests: number;
  inputSemantics: InputSemantics | 'mixed';
  totalInput: MetricValue;
  cacheRead: MetricValue;
  cacheWrite: MetricValue;
  uncachedInput: MetricValue;
  output: MetricValue;
  reasoning: MetricValue;
  cacheHitRate: MetricValue;
  cacheHitSampleCount: number;
  toolFailures: number;
  coverageRatio: number | null;
  coverageNote: string;
  lastSuccessUtc: string | null;
}

export interface TrendPoint {
  bucket: string;
  agent: AgentType;
  sourceId: string;
  confirmedRequests: number | null;
  eventsCount: number;
  totalInput: number | null;
  cacheRead: number | null;
  output: number | null;
  semantics: InputSemantics | 'mixed';
}

export interface OverviewDashboardRank {
  key: string;
  label: string;
  total: number;
  recordCount: number;
}

export interface OverviewDashboardDay {
  date: string;
  input: number;
  output: number;
  total: number;
  recordCount: number;
  cacheRead: number | null;
}

export interface OverviewDashboard {
  today: string;
  days: OverviewDashboardDay[];
  rankings: {
    agent: OverviewDashboardRank[];
    model: OverviewDashboardRank[];
    project: OverviewDashboardRank[];
  };
  excludedAgents: string[];
}

export interface OverviewResponse {
  generatedAtUtc: string;
  timezone: string;
  dashboard?: OverviewDashboard;
  filterSummary: {
    startUtc: string | null;
    endUtc: string | null;
    scanRangeNote: string;
    statRangeNote: string;
  };
  activeSourceCount: number;
  totalSourceCount: number;
  totalSessions: number;
  confirmedRequests: MetricValue;
  verifiableInputSummary: {
    label: string;
    value: number | null;
    quality: MetricQuality;
    includedAgents: AgentType[];
    excludedAgents: Array<{ agent: AgentType; reason: string }>;
  };
  verifiableOutputSummary: {
    label: string;
    value: number | null;
    quality: MetricQuality;
    includedAgents: AgentType[];
  };
  cacheHitSummary: {
    rate: number | null;
    quality: MetricQuality;
    sampleCount: number;
    includedAgents: AgentType[];
    excludedNote: string;
  };
  toolFailureCount: number;
  avgIngestDelayMs: number | null;
  coverageNotices: string[];
  bySource: SourceOverviewSlice[];
  trends: TrendPoint[];
  recentSessions: SessionListItem[];
  availableProjects: string[];
  availableModels: string[];
}

export type SessionSortField = 'recent_activity' | 'duration' | 'known_usage';
export type SortDirection = 'asc' | 'desc';

export interface SessionListQuery {
  filter: QueryFilter;
  sortBy?: SessionSortField;
  sortDir?: SortDirection;
  cursor?: string | null;
  limit?: number;
}

export interface SessionListItem {
  id: string;
  sourceId: string;
  agent: AgentType;
  rootAlias: string;
  externalId: string;
  parentId: string | null;
  projectKey: string | null;
  model: string | null;
  status: string;
  startUtc: string | null;
  endUtc: string | null;
  fileLastActivityUtc: string | null;
  timeBasis: TimeBasis;
  durationMs: number | null;
  turnsCount: number;
  confirmedRequests: number | null;
  knownTotalInput: number | null;
  knownOutput: number | null;
  latestRequestInput: number | null;
  inputSemantics: InputSemantics | 'mixed';
  usageQuality: MetricQuality;
  toolCallCount: number;
  toolFailureCount: number;
  hasCompaction: boolean;
  hasTruncation: boolean;
}

export interface PaginatedResult<T> {
  items: T[];
  nextCursor: string | null;
  totalCount: number;
}

export interface TimelineToolCall {
  id: string;
  callKey: string | null;
  tool: string;
  server: string | null;
  status: 'success' | 'failure' | 'cancelled' | 'incomplete' | 'unknown' | 'orphan_result';
  durationMs: number | null;
  resultLength: number | null;
  linkLevel: LinkLevel;
  beginEventId: string | null;
  endEventId: string | null;
  truncated: boolean;
  isMcp: boolean;
}

export interface TimelineEventItem {
  id: string;
  sessionId: string;
  turnId: string | null;
  requestId: string | null;
  kind: EventKind;
  role: string | null;
  model: string | null;
  status: string | null;
  stepIndex: number | null;
  occurredAtUtc: string | null;
  observedAtUtc: string;
  timeBasis: TimeBasis;
  quality: MetricQuality;
  linkLevel: LinkLevel;
  locator: EventLocator;
  adapterVersion: string;
  summary: string;
  truncated: boolean;
  hasCompaction: boolean;
  hasCancellation: boolean;
  usage: {
    factKey: string;
    scope: UsageScope;
    mode: UsageMode;
    semantics: InputSemantics;
    counted: boolean;
    metrics: UsageMetrics;
    formulaNote: string;
  } | null;
  toolCalls: TimelineToolCall[];
}

export interface TimelineTurnGroup {
  turnId: string;
  externalId: string | null;
  sequence: number;
  status: string;
  basis: string;
  startedAtUtc: string | null;
  endedAtUtc: string | null;
  events: TimelineEventItem[];
}

export interface SessionTimelineResponse {
  session: SessionListItem;
  childSessions: SessionListItem[];
  turns: TimelineTurnGroup[];
  unassignedEvents: TimelineEventItem[];
  comparableRequests: Array<{
    eventId: string;
    requestId: string;
    label: string;
    model: string | null;
    occurredAtUtc: string | null;
    inputValue: number | null;
    outputValue: number | null;
    semantics: InputSemantics;
    sequence: number;
  }>;
  eventCount?: number;
  comparableRequestCount?: number;
  pagination?: {
    page: number;
    pageSize: number;
    totalEvents: number;
    totalPages: number;
    startIndex: number;
    endIndex: number;
    turnEventCount: number;
    unassignedEventCount: number;
    unassignedStartIndex: number | null;
    selectedEventGlobalIndex: number | null;
    selectedEventPage: number | null;
  };
  turnIndex?: Array<{
    turnId: string;
    externalId: string | null;
    sequence: number;
    status: string;
    basis: string;
    startedAtUtc: string | null;
    endedAtUtc: string | null;
    eventCount: number;
    firstGlobalIndex: number | null;
  }>;
}

export interface EvidenceDetailResponse {
  eventId: string;
  sourceId: string;
  agent: AgentType;
  fileAlias: string;
  generation: number;
  offset: number;
  byteLength: number;
  ordinal: number;
  eventKind: EventKind;
  adapterVersion: string;
  occurredAtUtc: string | null;
  timeBasis: TimeBasis;
  quality: MetricQuality;
  linkLevel: LinkLevel;
  usage: TimelineEventItem['usage'];
  contextItems: Array<{
    category: ContextCategory;
    lengthChars: number;
    lengthBytes: number;
    tokenEstimate: number | null;
    tokenizerId: string;
    truncated: boolean;
  }>;
  preview: {
    loaded: boolean;
    redactedText: string | null;
    redactionCount: number;
    redactionTypes: string[];
    previewBytes: number;
    truncated: boolean;
    error: AppError | null;
  };
}

export interface UsageAnalyticsQuery {
  filter: QueryFilter;
  granularity: 'day' | 'week' | 'month';
  groupBy: 'agent' | 'project' | 'model';
}

export interface UsageBreakdownRow {
  groupKey: string;
  agent: AgentType;
  projectKey: string | null;
  model: string | null;
  semantics: InputSemantics;
  confirmedRequests: number | null;
  verifiedUsageRecords: number;
  input: MetricValue;
  cacheRead: MetricValue;
  cacheWrite: MetricValue;
  uncached: MetricValue;
  output: MetricValue;
  reasoning: MetricValue;
  totalInput: MetricValue;
  cacheHitRate: MetricValue;
  latestContextInput: MetricValue;
  contextCapacity: MetricValue;
  separateFieldsNote?: string;
}

export interface DailyTokenTotalRow {
  date: string;
  input: number | null;
  output: number | null;
  total: number | null;
  recordCount: number;
}

export interface DailyTokenTotals {
  timezone: string;
  todayDate: string;
  formula: string;
  today: DailyTokenTotalRow;
  range: {
    input: number | null;
    output: number | null;
    total: number | null;
    recordCount: number;
  };
  days: DailyTokenTotalRow[];
  excluded: {
    incomparable: number;
    snapshotOrCumulative: number;
    undated: number;
    missingFields: number;
  };
  notes: {
    timezone: string;
    formula: string;
    missingData: string;
    excludedSources: string;
  };
}

export interface UsageAnalyticsResponse {
  granularity: 'day' | 'week' | 'month';
  timezone: string;
  dailyTotals: DailyTokenTotals;
  rows: UsageBreakdownRow[];
  series: Array<{
    bucket: string;
    agent: AgentType;
    semantics: InputSemantics;
    totalInput: number | null;
    cacheRead: number | null;
    cacheWrite: number | null;
    uncached: number | null;
    output: number | null;
    reasoning: number | null;
    rawInput: number | null;
  }>;
  antigravityRawSteps: Array<{
    eventId: string;
    sessionId: string;
    stepIndex: number | null;
    model: string | null;
    occurredAtUtc: string | null;
    kind: EventKind;
    counted: boolean;
    inputRaw: number | null;
    cacheReadRaw: number | null;
    outputRaw: number | null;
    reasoningRaw: number | null;
    note: string;
  }>;
  cursorCliSeparateRecords: Array<{
    eventId: string;
    sessionId: string;
    occurredAtUtc: string | null;
    model: string | null;
    inputTokens: number | null;
    outputTokens: number | null;
    cacheReadTokens: number | null;
    cacheWriteTokens: number | null;
    note: string;
  }>;
  warnings: string[];
}

export interface ContextComparisonRequest {
  sessionId: string;
  fromEventId: string;
  toEventId: string;
}

export interface ContextCategoryDelta {
  category: ContextCategory;
  label: string;
  fromChars: number;
  toChars: number;
  deltaChars: number;
  deltaBytes: number;
  deltaTokenEstimate: number | null;
  tokenizerId: string;
  truncated: boolean;
  evidenceEventIds: string[];
}

export interface ContextComparisonResponse {
  sessionId: string;
  fromEventId: string;
  toEventId: string;
  fromModel: string | null;
  toModel: string | null;
  fromInput: MetricValue;
  fromOutput: MetricValue;
  toInput: MetricValue;
  netDeltaReference: MetricValue;
  formulaText: string;
  comparable: boolean;
  viewMode: 'attribution' | 'event_delta_only';
  incomparableReasons: string[];
  hasCompactionBetween: boolean;
  hasModelSwitch: boolean;
  hasBranchSwitch: boolean;
  hasTruncation: boolean;
  estimationMethod: string;
  categories: ContextCategoryDelta[];
  observedEstimateTotalDelta: number | null;
  unattributedResidual: MetricValue;
  estimationExceedsInput: boolean;
  intermediateEvents: Array<{
    eventId: string;
    kind: EventKind;
    occurredAtUtc: string | null;
    summary: string;
    category: ContextCategory | null;
    lengthBytes: number;
    truncated: boolean;
  }>;
}

export interface ToolStatRow {
  tool: string;
  server: string | null;
  isMcp: boolean;
  agent: AgentType;
  projectKey: string | null;
  totalCalls: number;
  successCount: number;
  failureCount: number;
  cancelledCount: number;
  unknownCount: number;
  orphanCount: number;
  knownSuccessRate: number | null;
  medianDurationMs: number | null;
  p95DurationMs: number | null;
  avgResultLength: number | null;
  maxResultLength: number | null;
  repeatRate: number | null;
  sampleEventIds: string[];
}

export interface SkillOrFileEvidenceRow {
  kind: 'skill' | 'file';
  name: string;
  agent: AgentType;
  projectKey: string | null;
  presenceStatus: 'directory_only' | 'explicit_read' | 'explicit_invoke' | 'read_and_invoke';
  directoryAppearances: number;
  explicitReadCount: number;
  explicitInvokeCount: number;
  errorCount: number;
  duplicateContentCount: number;
  lastSeenUtc: string | null;
  sampleEventIds: string[];
  note: string;
}

export interface OptimizationClue {
  id: string;
  ruleId: OptimizationRuleId;
  severity: 'info' | 'warning';
  title: string;
  description: string;
  agent: AgentType;
  projectKey: string | null;
  sessionId: string | null;
  metricSummary: string;
  limitationNote: string;
  evidenceEventIds: string[];
}

export interface RuleSetting {
  ruleId: OptimizationRuleId;
  enabled: boolean;
  label: string;
  description: string;
  thresholdJson: Record<string, number>;
}

export interface ToolsAndSkillsResponse {
  mcpTools: ToolStatRow[];
  shellAndBuiltinTools: ToolStatRow[];
  files: SkillOrFileEvidenceRow[];
  skills: SkillOrFileEvidenceRow[];
  clues: OptimizationClue[];
  ruleSettings: RuleSetting[];
}

export interface DiagnosticIssueRow {
  id: string;
  sourceId: string;
  agent: AgentType;
  fileAlias: string | null;
  offset: number | null;
  code: IssueCode;
  count: number;
  message: string;
  lastSeenUtc: string;
  repairHint: string;
}

export interface DiagnosticsSummary {
  totalIssues: number;
  byCode: Record<string, number>;
  issues: DiagnosticIssueRow[];
  sources: SourceRecord[];
}

export type ExportReportKind = 'sessions' | 'daily_usage' | 'tools';

export interface ExportRequest {
  filter: QueryFilter;
  format: 'csv' | 'json';
  reportKind?: ExportReportKind;
  targetFileToken?: string;
  targetPath?: string;
}

export interface ExportResult {
  exportedRows: number;
  format: 'csv' | 'json';
  outputPathAlias: string;
  redactionPolicy: string;
  timezone: string;
  missingFieldStats: Record<string, number>;
  generatedAtUtc: string;
  truncated?: boolean;
  reportKind?: ExportReportKind;
}

export interface PurgeRequest {
  sourceId?: string | 'all';
  startUtc?: string | null;
  endUtc?: string | null;
  pauseIngestion: boolean;
  confirmationToken: string;
}

export interface PurgeResult {
  deletedEvents: number;
  deletedSessions: number;
  deletedUsageFacts: number;
  deletedToolCalls: number;
  pausedSourceIds: string[];
  exclusionRecorded: boolean;
  sourceFilesUntouched: true;
}

export interface DiagnosticBundleResult {
  outputPathAlias: string;
  generatedAtUtc: string;
  issueCount: number;
  containsRawContent: false;
  containsFullPaths: false;
}
