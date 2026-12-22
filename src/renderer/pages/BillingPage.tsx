import React, { useCallback, useEffect, useMemo, useState } from 'react';
import { formatLocalTime } from '../../shared/format';
import { p1 } from '../api/p1';
import { KpiCard } from '../components/KpiCard';

interface BillingStatus {
  enabled: boolean;
  defaultEnabled: boolean;
  activeBatchCount: number;
  activeRowCount: number;
  independentView: boolean;
  pollutesMainUsage: boolean;
  enableSteps: string[];
  previewNotes: string[];
  mappingVersions: string[];
}

interface BillingTotals {
  rowCount: number;
  linkedCount: number;
  unlinkedCount: number;
  inputTokens: string | null;
  outputTokens: string | null;
  cacheRead: string | null;
  cacheWrite: string | null;
  inputWithCacheWrite: string | null;
  inputWithoutCacheWrite: string | null;
  totalTokens: string | null;
  costUsd: string | null;
  unknownInputCount: number;
  unknownCostCount: number;
}

interface BillingGroup {
  key: string;
  rowCount: number;
  outputTokens: string | null;
  cacheRead: string | null;
  costUsd: string | null;
}

interface BillingRow {
  id: string;
  batchId: string;
  rowIndex: number;
  stableRowId: string | null;
  occurredUtc: string | null;
  occurredRaw: string | null;
  timeBasis: string;
  timezone: string | null;
  model: string | null;
  kind: string | null;
  maxMode: string | null;
  inputWithCacheWrite: string | null;
  inputWithoutCacheWrite: string | null;
  cacheRead: string | null;
  cacheWrite: string | null;
  inputTokens: string | null;
  outputTokens: string | null;
  totalTokens: string | null;
  costUsd: string | null;
  billingBasis: string | null;
  sessionExternalId: string | null;
  linkedSessionId: string | null;
  linkLevel: string;
  sameValueGroup: string | null;
}

interface BillingBatch {
  id: string;
  digest: string;
  fileAlias: string;
  mappingVersion: string;
  timezone: string | null;
  costUnit: string;
  tokenUnit: string;
  billingBasis: string;
  importedUtc: string;
  rowCount: number;
  linkedCount: number;
  unlinkedCount: number;
  conflictCount: number;
  overlapCount: number;
  missingIdCount: number;
  revoked: boolean;
  revokedUtc: string | null;
}

interface BillingView {
  totals: BillingTotals;
  byModel: BillingGroup[];
  byKind: BillingGroup[];
  rows: BillingRow[];
  batches: BillingBatch[];
}

interface ColumnMapping {
  version: string;
  occurredAt: string | null;
  model: string | null;
  kind: string | null;
  maxMode: string | null;
  inputWithCacheWrite: string | null;
  inputWithoutCacheWrite: string | null;
  cacheRead: string | null;
  cacheWrite: string | null;
  inputTokens: string | null;
  outputTokens: string | null;
  totalTokens: string | null;
  cost: string | null;
  sessionId: string | null;
  rowId: string | null;
  userDetected: boolean;
}

interface PreviewRow {
  rowIndex: number;
  stableRowId: string | null;
  occurredRaw: string | null;
  occurredUtc: string | null;
  timeBasis: string;
  timezoneIssue: string | null;
  model: string | null;
  kind: string | null;
  cacheRead: string | null;
  outputTokens: string | null;
  costUsd: string | null;
  sessionExternalId: string | null;
  linkLevel: string;
  parseIssues: string[];
}

interface PreviewReport {
  digest: string;
  fileAlias: string;
  headers: string[];
  mappingVersion: string;
  mappingAuto: boolean;
  mapping: ColumnMapping;
  timezoneRequired: boolean;
  timezone: string | null;
  costUnit: string;
  tokenUnit: string;
  billingBasis: string;
  duplicateFile: boolean;
  existingBatchId: string | null;
  rowCount: number;
  issueCount: number;
  missingIdCount: number;
  sameValueConflictCount: number;
  stableIdDuplicateCount: number;
  crossBatchOverlapCount: number;
  dstIssueCount: number;
  linkedPreviewCount: number;
  unlinkedPreviewCount: number;
  canImport: boolean;
  blockReasons: string[];
  sampleRows: PreviewRow[];
  sameValueGroups: Array<{ fingerprint: string; rowIndexes: number[]; count: number; reason: string }>;
  overlapSamples: Array<{ rowIndex: number; fingerprint: string; reason: string }>;
  userColumnDetected: boolean;
  userColumnPersisted: boolean;
}

interface PickResult {
  cancelled: boolean;
  authToken?: string;
  fileAlias?: string;
  digest?: string;
  expiresInSeconds?: number;
}

const FALLBACK_ENABLE_STEPS = [
  '阅读说明：导入结果只进入本地独立账单视图，不会写入主用量或按时间摊派到会话。',
  '打开本模块开关。开关默认关闭，状态会持久保存。',
  '使用系统文件选择器挑选 Cursor 导出的本地 CSV，后端只发放短时授权令牌。',
  '核对自动或手动表头映射、时区、夏令时、单位和计费口径。时区不明确时必须指定。',
  '审阅无稳定行 ID 的同值冲突和跨批重叠。同值合法记录不会被自动删除。',
  '确认后导入。整文件哈希防止重复导入，可按批次撤销。'
];

const FALLBACK_PREVIEW_NOTES = [
  '支持 UTF-8 BOM、引号字段、金额符号、缓存列和用量列。',
  '没有精确会话 ID 的账单行保持未关联，只在本页展示。',
  '预览和导入都必须携带选文件后获得的短时令牌，前端不能提交本地路径。'
];

const TIMEZONE_OPTIONS = [
  'UTC',
  'Asia/Shanghai',
  'Asia/Tokyo',
  'America/New_York',
  'America/Los_Angeles',
  'Europe/London',
  'Europe/Berlin'
];

const MAPPING_FIELDS: Array<{ key: keyof ColumnMapping; label: string }> = [
  { key: 'occurredAt', label: '时间' },
  { key: 'model', label: '模型' },
  { key: 'kind', label: '计费类型' },
  { key: 'maxMode', label: 'Max Mode' },
  { key: 'inputWithCacheWrite', label: '输入（含缓存写入）' },
  { key: 'inputWithoutCacheWrite', label: '输入（不含缓存写入）' },
  { key: 'inputTokens', label: '输入 Token' },
  { key: 'cacheRead', label: '缓存读取' },
  { key: 'cacheWrite', label: '缓存写入' },
  { key: 'outputTokens', label: '输出 Token' },
  { key: 'totalTokens', label: '总 Token' },
  { key: 'cost', label: '金额' },
  { key: 'sessionId', label: '会话 / 对话 ID' },
  { key: 'rowId', label: '稳定行 ID' }
];

function displayUnknown(value: string | number | null | undefined): string {
  if (value === null || value === undefined || value === '') return '—';
  return String(value);
}

function errorText(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

export const BillingPage: React.FC = () => {
  const [status, setStatus] = useState<BillingStatus | null>(null);
  const [view, setView] = useState<BillingView | null>(null);
  const [preview, setPreview] = useState<PreviewReport | null>(null);
  const [authToken, setAuthToken] = useState<string | null>(null);
  const [fileAlias, setFileAlias] = useState<string | null>(null);
  const [timezone, setTimezone] = useState('Asia/Shanghai');
  const [useExplicitTimezone, setUseExplicitTimezone] = useState(false);
  const [costUnit, setCostUnit] = useState('auto');
  const [tokenUnit, setTokenUnit] = useState('tokens');
  const [billingBasis, setBillingBasis] = useState('from_kind');
  const [dstPolicy, setDstPolicy] = useState('reject');
  const [overlapPolicy, setOverlapPolicy] = useState('keep_all');
  const [mappingVersion, setMappingVersion] = useState('');
  const [manualMapping, setManualMapping] = useState<Record<string, string>>({});
  const [useManualMapping, setUseManualMapping] = useState(false);
  const [confirmConflicts, setConfirmConflicts] = useState(false);
  const [busy, setBusy] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const loadStatusAndView = useCallback(async () => {
    const nextStatus = await p1<BillingStatus>('billing', 'get_status');
    setStatus(nextStatus);
    const nextView = await p1<BillingView>('billing', 'query_view', { limit: 100 });
    setView(nextView);
  }, []);

  useEffect(() => {
    loadStatusAndView().catch((err) => setError(errorText(err)));
  }, [loadStatusAndView]);

  const enabled = status?.enabled === true;

  const previewPayload = useMemo(() => {
    const payload: Record<string, unknown> = {
      authToken,
      costUnit,
      tokenUnit,
      billingBasis,
      dstPolicy,
      overlapPolicy,
      confirmConflicts
    };
    if (useExplicitTimezone || preview?.timezoneRequired) {
      payload.timezone = timezone;
    }
    if (mappingVersion) payload.mappingVersion = mappingVersion;
    if (useManualMapping) {
      payload.mapping = {
        version: 'manual-v1',
        occurredAt: manualMapping.occurredAt || null,
        model: manualMapping.model || null,
        kind: manualMapping.kind || null,
        maxMode: manualMapping.maxMode || null,
        inputWithCacheWrite: manualMapping.inputWithCacheWrite || null,
        inputWithoutCacheWrite: manualMapping.inputWithoutCacheWrite || null,
        cacheRead: manualMapping.cacheRead || null,
        cacheWrite: manualMapping.cacheWrite || null,
        inputTokens: manualMapping.inputTokens || null,
        outputTokens: manualMapping.outputTokens || null,
        totalTokens: manualMapping.totalTokens || null,
        cost: manualMapping.cost || null,
        sessionId: manualMapping.sessionId || null,
        rowId: manualMapping.rowId || null
      };
    }
    return payload;
  }, [
    authToken,
    billingBasis,
    confirmConflicts,
    costUnit,
    dstPolicy,
    manualMapping,
    mappingVersion,
    overlapPolicy,
    preview?.timezoneRequired,
    timezone,
    tokenUnit,
    useExplicitTimezone,
    useManualMapping
  ]);

  const handleToggle = async () => {
    setBusy('toggle');
    setError(null);
    try {
      const next = await p1<BillingStatus>('billing', 'set_enabled', { enabled: !enabled });
      setStatus(next);
      setNotice(next.enabled ? '已启用 Cursor 账单导入。' : '已关闭 Cursor 账单导入，已导入批次仍可查看或撤销。');
      await loadStatusAndView();
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(null);
    }
  };

  const handlePick = async () => {
    setBusy('pick');
    setError(null);
    setPreview(null);
    try {
      const picked = await p1<PickResult>('billing', 'pick_csv');
      if (picked.cancelled || !picked.authToken) {
        setNotice('已取消选择 CSV。');
        return;
      }
      setAuthToken(picked.authToken);
      setFileAlias(picked.fileAlias ?? 'usage.csv');
      setConfirmConflicts(false);
      const report = await p1<PreviewReport>('billing', 'preview', {
        authToken: picked.authToken,
        costUnit,
        tokenUnit,
        billingBasis,
        dstPolicy
      });
      setPreview(report);
      setMappingVersion(report.mappingVersion);
      setUseExplicitTimezone(report.timezoneRequired);
      setNotice(`已读取 ${picked.fileAlias ?? 'CSV'} 的表头与样例行，尚未写入账单库。`);
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(null);
    }
  };

  const handlePreview = async () => {
    if (!authToken) return;
    setBusy('preview');
    setError(null);
    try {
      const report = await p1<PreviewReport>('billing', 'preview', previewPayload);
      setPreview(report);
      setNotice('已按当前映射、时区、单位和计费口径重新预览。');
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(null);
    }
  };

  const handleSaveMapping = async () => {
    setBusy('mapping');
    setError(null);
    try {
      await p1('billing', 'save_mapping', {
        mappingVersion: 'manual-v1',
        name: '手动列映射',
        mapping: previewPayload.mapping ?? manualMapping
      });
      setNotice('已保存手动列映射。');
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(null);
    }
  };

  const handleImport = async () => {
    if (!authToken) return;
    setBusy('import');
    setError(null);
    try {
      const result = await p1<{
        batchId: string;
        rowCount: number;
        linkedCount: number;
        unlinkedCount: number;
      }>('billing', 'import_batch', previewPayload);
      setAuthToken(null);
      setPreview(null);
      setNotice(
        `已导入批次 ${result.batchId}：${result.rowCount} 行，精确关联 ${result.linkedCount}，未关联 ${result.unlinkedCount}。主用量未被改写。`
      );
      await loadStatusAndView();
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(null);
    }
  };

  const handleRevoke = async (batchId: string) => {
    setBusy(`revoke-${batchId}`);
    setError(null);
    try {
      const result = await p1<{ removedRowCount: number }>('billing', 'revoke_batch', { batchId });
      setNotice(`已撤销批次，移除 ${result.removedRowCount} 行账单明细。`);
      await loadStatusAndView();
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(null);
    }
  };

  const totals = view?.totals;
  const needsConflictConfirm =
    (preview?.sameValueConflictCount ?? 0) > 0 || (preview?.crossBatchOverlapCount ?? 0) > 0;

  return (
    <div className="stack">
      {error && <div className="notice notice-err">{error}</div>}
      {notice && <div className="notice notice-info">{notice}</div>}

      <div className="card">
        <div className="card-header">
          <div>
            <h2 className="card-title">Cursor 账单 CSV 导入</h2>
            <div className="card-subtitle">独立本地账单视图，默认关闭，不污染主用量统计</div>
          </div>
          <button className={`btn ${enabled ? '' : 'btn-primary'}`} disabled={busy !== null} onClick={handleToggle}>
            {enabled ? '关闭模块' : '启用模块'}
          </button>
        </div>
        <div className="notice notice-warn" style={{ marginBottom: 12 }}>
          账单行只在本页展示。没有精确会话 ID 时保持未关联，不会按时间近似摊派到会话，也不会写入用量事实表。
        </div>
        <ol style={{ margin: '0 0 8px 18px', color: 'var(--text-secondary)', padding: 0 }}>
          {(status?.enableSteps ?? FALLBACK_ENABLE_STEPS).map((step) => (
            <li key={step} style={{ marginBottom: 6 }}>
              {step}
            </li>
          ))}
        </ol>
        <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
          <span className={`badge ${enabled ? 'badge-ok' : 'badge-muted'}`}>{enabled ? '已启用' : '默认关闭'}</span>
          <span className="badge badge-info">独立视图</span>
          <span className="badge badge-muted">活跃批次 {status?.activeBatchCount ?? 0}</span>
          <span className="badge badge-muted">活跃明细 {status?.activeRowCount ?? 0}</span>
        </div>
      </div>

      <div className="card">
        <div className="card-header">
          <div>
            <h2 className="card-title">功能预览</h2>
            <div className="card-subtitle">启用前即可阅读导入边界；真正读文件需打开开关并选择本地 CSV</div>
          </div>
        </div>
        <ul style={{ margin: 0, paddingLeft: 18, color: 'var(--text-secondary)' }}>
          {(status?.previewNotes ?? FALLBACK_PREVIEW_NOTES).map((note) => (
            <li key={note} style={{ marginBottom: 6 }}>
              {note}
            </li>
          ))}
        </ul>
      </div>

      {enabled && (
        <div className="card">
          <div className="card-header">
            <div>
              <h2 className="card-title">选择并预览 CSV</h2>
              <div className="card-subtitle">通过系统对话框授权，预览与导入只接受短时令牌</div>
            </div>
            <button className="btn btn-primary" disabled={busy !== null} onClick={handlePick}>
              选择本地 CSV
            </button>
          </div>
          {fileAlias && (
            <div style={{ marginBottom: 12, color: 'var(--text-secondary)' }}>
              当前文件别名 <span className="mono">{fileAlias}</span>
              {authToken ? ' · 授权令牌有效' : ' · 令牌已用于导入或失效'}
            </div>
          )}
          <div className="filter-bar" style={{ marginBottom: 12 }}>
            <label className="filter-group">
              <span>时区</span>
              <select className="select" value={timezone} onChange={(e) => setTimezone(e.target.value)}>
                {TIMEZONE_OPTIONS.map((tz) => (
                  <option key={tz} value={tz}>
                    {tz}
                  </option>
                ))}
              </select>
            </label>
            <label className="filter-group">
              <input
                type="checkbox"
                checked={useExplicitTimezone || preview?.timezoneRequired === true}
                onChange={(e) => setUseExplicitTimezone(e.target.checked)}
              />
              <span>明确指定时区{preview?.timezoneRequired ? '（当前文件必填）' : ''}</span>
            </label>
            <label className="filter-group">
              <span>金额单位</span>
              <select className="select" value={costUnit} onChange={(e) => setCostUnit(e.target.value)}>
                <option value="auto">自动识别美元 / 美分列</option>
                <option value="usd">美元</option>
                <option value="cents">美分</option>
              </select>
            </label>
            <label className="filter-group">
              <span>用量单位</span>
              <select className="select" value={tokenUnit} onChange={(e) => setTokenUnit(e.target.value)}>
                <option value="tokens">Token</option>
              </select>
            </label>
            <label className="filter-group">
              <span>计费口径</span>
              <select className="select" value={billingBasis} onChange={(e) => setBillingBasis(e.target.value)}>
                <option value="from_kind">沿用 CSV Kind 原值</option>
                <option value="Included">Included</option>
                <option value="On-Demand">On-Demand</option>
                <option value="Usage-based">Usage-based</option>
              </select>
            </label>
            <label className="filter-group">
              <span>夏令时</span>
              <select className="select" value={dstPolicy} onChange={(e) => setDstPolicy(e.target.value)}>
                <option value="reject">缺口或重叠时拒绝</option>
                <option value="earlier">重叠取较早偏移</option>
                <option value="later">重叠取较晚偏移</option>
              </select>
            </label>
            <label className="filter-group">
              <span>跨批重叠</span>
              <select className="select" value={overlapPolicy} onChange={(e) => setOverlapPolicy(e.target.value)}>
                <option value="keep_all">保留同值合法记录</option>
                <option value="skip_fingerprint_matches">跳过跨批同值指纹</option>
              </select>
            </label>
            <label className="filter-group">
              <span>映射版本</span>
              <select className="select" value={mappingVersion} onChange={(e) => setMappingVersion(e.target.value)}>
                <option value="">自动识别</option>
                <option value="cursor-dashboard-v1">cursor-dashboard-v1</option>
                <option value="cursor-tokens-v2">cursor-tokens-v2</option>
                <option value="manual-v1">manual-v1</option>
              </select>
            </label>
            <label className="filter-group">
              <input type="checkbox" checked={useManualMapping} onChange={(e) => setUseManualMapping(e.target.checked)} />
              <span>手动映射表头</span>
            </label>
            <button className="btn btn-sm" disabled={!authToken || busy !== null} onClick={handlePreview}>
              重新预览
            </button>
          </div>

          {useManualMapping && preview && (
            <div className="table-wrap" style={{ marginBottom: 12 }}>
              <table className="data-table">
                <thead>
                  <tr>
                    <th>规范字段</th>
                    <th>CSV 列</th>
                  </tr>
                </thead>
                <tbody>
                  {MAPPING_FIELDS.map((field) => (
                    <tr key={field.key}>
                      <td>{field.label}</td>
                      <td>
                        <select
                          className="select"
                          value={manualMapping[field.key] ?? ''}
                          onChange={(e) =>
                            setManualMapping((prev) => ({
                              ...prev,
                              [field.key]: e.target.value
                            }))
                          }
                        >
                          <option value="">未映射</option>
                          {preview.headers.map((header) => (
                            <option key={header} value={header}>
                              {header}
                            </option>
                          ))}
                        </select>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
              <div style={{ marginTop: 8 }}>
                <button className="btn btn-sm" disabled={busy !== null} onClick={handleSaveMapping}>
                  保存手动映射
                </button>
              </div>
            </div>
          )}

          {preview && (
            <>
              <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', marginBottom: 12 }}>
                <span className="badge badge-info">{preview.mappingAuto ? '自动映射' : '指定映射'} {preview.mappingVersion}</span>
                <span className={`badge ${preview.duplicateFile ? 'badge-err' : 'badge-ok'}`}>
                  {preview.duplicateFile ? '文件哈希重复' : '文件哈希可用'}
                </span>
                <span className={`badge ${preview.timezoneRequired ? 'badge-warn' : 'badge-ok'}`}>
                  {preview.timezoneRequired ? '时区需明确' : '时间含偏移'}
                </span>
                <span className="badge badge-muted">缺会话 ID {preview.missingIdCount}</span>
                <span className="badge badge-muted">同值冲突 {preview.sameValueConflictCount}</span>
                <span className="badge badge-muted">跨批重叠 {preview.crossBatchOverlapCount}</span>
                <span className="badge badge-muted">精确关联预览 {preview.linkedPreviewCount}</span>
                {preview.userColumnDetected && <span className="badge badge-warn">检测到用户列，不会入库</span>}
              </div>
              {preview.blockReasons.length > 0 && (
                <div className="notice notice-warn" style={{ marginBottom: 12 }}>
                  {preview.blockReasons.join('；')}
                </div>
              )}
              {preview.sameValueGroups.length > 0 && (
                <div className="notice notice-warn" style={{ marginBottom: 12 }}>
                  无稳定行 ID 的同值记录已列出，导入时会全部保留，不会自动删除。
                </div>
              )}
              {preview.overlapSamples.length > 0 && (
                <div className="notice notice-warn" style={{ marginBottom: 12 }}>
                  发现跨批同值重叠。缺少稳定行 ID 时只提示冲突，默认保留合法同值记录。
                </div>
              )}
              <div className="table-wrap">
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>行</th>
                      <th>原始时间</th>
                      <th>UTC</th>
                      <th>模型</th>
                      <th>口径</th>
                      <th className="right">缓存读取</th>
                      <th className="right">输出</th>
                      <th className="right">金额 USD</th>
                      <th>会话关联</th>
                    </tr>
                  </thead>
                  <tbody>
                    {preview.sampleRows.map((row) => (
                      <tr key={row.rowIndex}>
                        <td className="num">{row.rowIndex}</td>
                        <td className="mono">{displayUnknown(row.occurredRaw)}</td>
                        <td className="mono">{row.occurredUtc ? formatLocalTime(row.occurredUtc) : '—'}</td>
                        <td>{displayUnknown(row.model)}</td>
                        <td>{displayUnknown(row.kind)}</td>
                        <td className="right num">{displayUnknown(row.cacheRead)}</td>
                        <td className="right num">{displayUnknown(row.outputTokens)}</td>
                        <td className="right num">{displayUnknown(row.costUsd)}</td>
                        <td>
                          <span className={`badge ${row.linkLevel === 'exact' ? 'badge-ok' : 'badge-muted'}`}>
                            {row.linkLevel === 'exact' ? '精确关联' : '未关联'}
                          </span>
                          {row.sessionExternalId ? ` ${row.sessionExternalId}` : ' 无会话 ID'}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
              {needsConflictConfirm && (
                <label className="filter-group" style={{ marginTop: 12 }}>
                  <input
                    type="checkbox"
                    checked={confirmConflicts}
                    onChange={(e) => setConfirmConflicts(e.target.checked)}
                  />
                  <span>我已审阅同值冲突与跨批重叠，确认按当前策略导入</span>
                </label>
              )}
              <div style={{ marginTop: 12, display: 'flex', gap: 8 }}>
                <button
                  className="btn btn-primary"
                  disabled={
                    !authToken ||
                    busy !== null ||
                    !preview.canImport ||
                    (needsConflictConfirm && !confirmConflicts)
                  }
                  onClick={handleImport}
                >
                  确认导入整批
                </button>
              </div>
            </>
          )}
        </div>
      )}

      <div className="kpi-grid">
        <KpiCard
          label="账单行"
          valueText={displayUnknown(totals?.rowCount ?? 0)}
          subtext="仅统计未撤销批次"
        />
        <KpiCard
          label="精确关联会话"
          valueText={displayUnknown(totals?.linkedCount ?? 0)}
          subtext={`未关联 ${displayUnknown(totals?.unlinkedCount ?? 0)}，不强配`}
        />
        <KpiCard
          label="缓存读取"
          valueText={displayUnknown(totals?.cacheRead)}
          isUnknown={totals?.cacheRead == null}
          subtext="账单原值，未知显示 —"
        />
        <KpiCard
          label="账单金额"
          valueText={totals?.costUsd ? `$${totals.costUsd}` : '—'}
          isUnknown={totals?.costUsd == null}
          subtext={`未知金额行 ${displayUnknown(totals?.unknownCostCount ?? 0)}`}
        />
      </div>

      <div className="card">
        <div className="card-header">
          <div>
            <h2 className="card-title">独立账单汇总</h2>
            <div className="card-subtitle">输入拆分列保持分列，不把不同语义加总进主用量</div>
          </div>
        </div>
        <div className="table-wrap">
          <table className="data-table">
            <thead>
              <tr>
                <th>指标</th>
                <th className="right">数值</th>
              </tr>
            </thead>
            <tbody>
              <tr>
                <td>输入 Token</td>
                <td className="right num">{displayUnknown(totals?.inputTokens)}</td>
              </tr>
              <tr>
                <td>输入（含缓存写入）</td>
                <td className="right num">{displayUnknown(totals?.inputWithCacheWrite)}</td>
              </tr>
              <tr>
                <td>输入（不含缓存写入）</td>
                <td className="right num">{displayUnknown(totals?.inputWithoutCacheWrite)}</td>
              </tr>
              <tr>
                <td>缓存写入</td>
                <td className="right num">{displayUnknown(totals?.cacheWrite)}</td>
              </tr>
              <tr>
                <td>输出 Token</td>
                <td className="right num">{displayUnknown(totals?.outputTokens)}</td>
              </tr>
              <tr>
                <td>总 Token</td>
                <td className="right num">{displayUnknown(totals?.totalTokens)}</td>
              </tr>
            </tbody>
          </table>
        </div>
      </div>

      <div className="card">
        <div className="card-header">
          <h2 className="card-title">按模型</h2>
        </div>
        {(view?.byModel.length ?? 0) === 0 ? (
          <div className="empty-state">尚无已导入账单。启用模块并导入 CSV 后在此显示。</div>
        ) : (
          <div className="table-wrap">
            <table className="data-table">
              <thead>
                <tr>
                  <th>模型</th>
                  <th className="right">行数</th>
                  <th className="right">输出</th>
                  <th className="right">缓存读取</th>
                  <th className="right">金额 USD</th>
                </tr>
              </thead>
              <tbody>
                {view?.byModel.map((item) => (
                  <tr key={item.key}>
                    <td>{item.key}</td>
                    <td className="right num">{item.rowCount}</td>
                    <td className="right num">{displayUnknown(item.outputTokens)}</td>
                    <td className="right num">{displayUnknown(item.cacheRead)}</td>
                    <td className="right num">{displayUnknown(item.costUsd)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </div>

      <div className="card">
        <div className="card-header">
          <h2 className="card-title">导入批次</h2>
        </div>
        {(view?.batches.length ?? 0) === 0 ? (
          <div className="empty-state">没有账单批次。</div>
        ) : (
          <div className="table-wrap">
            <table className="data-table">
              <thead>
                <tr>
                  <th>文件别名</th>
                  <th>映射</th>
                  <th>导入时间</th>
                  <th className="right">行数</th>
                  <th>状态</th>
                  <th></th>
                </tr>
              </thead>
              <tbody>
                {view?.batches.map((batch) => (
                  <tr key={batch.id}>
                    <td>
                      <div>{batch.fileAlias}</div>
                      <div className="mono" style={{ color: 'var(--text-muted)' }}>
                        {batch.digest.slice(0, 12)}
                      </div>
                    </td>
                    <td>{batch.mappingVersion}</td>
                    <td>{formatLocalTime(batch.importedUtc)}</td>
                    <td className="right num">{batch.revoked ? 0 : batch.rowCount}</td>
                    <td>
                      <span className={`badge ${batch.revoked ? 'badge-muted' : 'badge-ok'}`}>
                        {batch.revoked ? '已撤销' : '有效'}
                      </span>
                    </td>
                    <td>
                      {!batch.revoked && (
                        <button
                          className="btn btn-sm btn-danger"
                          disabled={busy !== null}
                          onClick={() => handleRevoke(batch.id)}
                        >
                          撤销整批
                        </button>
                      )}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </div>

      <div className="card">
        <div className="card-header">
          <h2 className="card-title">账单明细</h2>
        </div>
        {(view?.rows.length ?? 0) === 0 ? (
          <div className="empty-state">独立账单视图为空。</div>
        ) : (
          <div className="table-wrap">
            <table className="data-table">
              <thead>
                <tr>
                  <th>时间</th>
                  <th>模型</th>
                  <th>口径</th>
                  <th className="right">缓存读取</th>
                  <th className="right">输出</th>
                  <th className="right">金额 USD</th>
                  <th>关联</th>
                </tr>
              </thead>
              <tbody>
                {view?.rows.map((row) => (
                  <tr key={row.id}>
                    <td>{row.occurredUtc ? formatLocalTime(row.occurredUtc) : displayUnknown(row.occurredRaw)}</td>
                    <td>{displayUnknown(row.model)}</td>
                    <td>{displayUnknown(row.billingBasis ?? row.kind)}</td>
                    <td className="right num">{displayUnknown(row.cacheRead)}</td>
                    <td className="right num">{displayUnknown(row.outputTokens)}</td>
                    <td className="right num">{displayUnknown(row.costUsd)}</td>
                    <td>
                      <span className={`badge ${row.linkLevel === 'exact' ? 'badge-ok' : 'badge-muted'}`}>
                        {row.linkLevel === 'exact' ? '精确关联' : '未关联'}
                      </span>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </div>
    </div>
  );
};
