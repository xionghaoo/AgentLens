import React, { useCallback, useEffect, useMemo, useState } from 'react';
import { formatDurationMs, formatLocalTime, formatNumber, formatPercent } from '../../shared/format';
import { p1 } from '../api/p1';

const MODULE_NAME = 'experiments';
const PAGE_SIZE = 20;
const MIN_RECOMMENDED_SAMPLES = 5;

type AgentFilter = 'all' | 'codex' | 'cursor' | 'antigravity';
type CompletionStatus = 'completed' | 'incomplete' | 'unknown';
type GroupSide = 'a' | 'b';

interface ModuleStatus {
  enabled: boolean;
  defaultEnabled: boolean;
  sessionCount: number;
  datedSessionCount: number;
  undatedSessionCount: number;
  experimentCount: number;
  agentSessionCounts: Record<string, number>;
  minRecommendedSamples: number;
  preview: {
    title: string;
    summary: string;
    privacy: string;
    rules: string[];
  };
  enableSteps: string[];
}

interface CandidateSession {
  id: string;
  agent: string;
  rootAlias: string;
  adapterVersion: string;
  externalId: string;
  projectKey: string | null;
  model: string | null;
  status: string;
  startUtc: string | null;
  endUtc: string | null;
  timeBasis: string;
  dateUnknown: boolean;
  durationMs: number | null;
  knownTotalInput: number | null;
  knownOutput: number | null;
  knownCacheRead: number | null;
  inputSemantics: string;
  usageUnknown: boolean;
}

interface CandidatePage {
  items: CandidateSession[];
  nextCursor: string | null;
  totalCount: number;
  limit: number;
}

interface ExperimentListItem {
  id: string;
  name: string;
  taskLabel: string;
  completionCriterion: string;
  updatedUtc: string;
  sampleCount: number;
}

interface SampleDraft {
  sessionId: string;
  completionStatus: CompletionStatus;
}

interface GroupDraft {
  configLabel: string;
  modelLabel: string;
  modelVersion: string;
  samples: SampleDraft[];
}

interface ExperimentDraft {
  id: string | null;
  name: string;
  taskLabel: string;
  completionCriterion: string;
  notes: string;
  groupA: GroupDraft;
  groupB: GroupDraft;
}

interface MetricSummary {
  sampleCount: number;
  validCount: number;
  unknownCount: number;
  median: number | null;
  dispersionIqr: number | null;
  min: number | null;
  max: number | null;
}

interface SampleView {
  sessionId: string;
  present: boolean;
  agent: string | null;
  model: string | null;
  adapterVersion: string | null;
  dateUnknown: boolean;
  startUtc: string | null;
  durationMs: number | null;
  inputTokens: number | null;
  cacheRead: number | null;
  outputTokens: number | null;
  semantics: string;
  completionStatus: string;
}

interface GroupStats {
  side: string;
  configLabel: string;
  declaredModel: string | null;
  declaredVersion: string | null;
  sampleCount: number;
  validSessionCount: number;
  missingSessionCount: number;
  undatedCount: number;
  unknownModelCount: number;
  observedModels: string[];
  observedVersions: string[];
  observedAgents: string[];
  semanticsSet: string[];
  input: MetricSummary;
  cache: MetricSummary;
  output: MetricSummary;
  duration: MetricSummary;
  completedCount: number;
  incompleteCount: number;
  unknownCompletionCount: number;
  completionRate: number | null;
  samples: SampleView[];
}

interface ComparisonResult {
  experimentId: string;
  taskLabel: string;
  completionCriterion: string;
  comparable: boolean;
  canClaimBenefit: boolean;
  benefitNote: string;
  reasons: Array<{ code: string; message: string }>;
  groupA: GroupStats;
  groupB: GroupStats;
  differences: {
    inputMedian: number | null;
    cacheMedian: number | null;
    outputMedian: number | null;
    durationMedian: number | null;
    completionRate: number | null;
  };
  minRecommendedSamples: number;
}

interface ExperimentRecord {
  id: string;
  name: string;
  taskLabel: string;
  completionCriterion: string;
  notes: string;
  createdUtc: string;
  updatedUtc: string;
  groupA: {
    configLabel: string;
    modelLabel: string | null;
    modelVersion: string | null;
    samples: SampleDraft[];
  };
  groupB: {
    configLabel: string;
    modelLabel: string | null;
    modelVersion: string | null;
    samples: SampleDraft[];
  };
}

interface LoadedExperiment {
  experiment: ExperimentRecord;
  comparison: ComparisonResult;
}

const AGENT_LABELS: Record<string, string> = {
  codex: 'Codex',
  cursor: 'Cursor',
  antigravity: 'Antigravity'
};

function emptyGroup(): GroupDraft {
  return { configLabel: '', modelLabel: '', modelVersion: '', samples: [] };
}

function emptyDraft(): ExperimentDraft {
  return {
    id: null,
    name: '',
    taskLabel: '',
    completionCriterion: '',
    notes: '',
    groupA: emptyGroup(),
    groupB: emptyGroup()
  };
}

function formatUnknownNumber(value: number | null | undefined): string {
  if (value === null || value === undefined || Number.isNaN(value)) {
    return '—';
  }
  return formatNumber(value);
}

function formatUnknownDuration(value: number | null | undefined): string {
  if (value === null || value === undefined) {
    return '—';
  }
  return formatDurationMs(value);
}

function formatSignedNumber(value: number | null | undefined): string {
  if (value === null || value === undefined || Number.isNaN(value)) {
    return '—';
  }
  const formatted = formatNumber(Math.abs(value));
  if (value > 0) return `+${formatted}`;
  if (value < 0) return `-${formatted}`;
  return formatted;
}

function formatSignedDuration(value: number | null | undefined): string {
  if (value === null || value === undefined || Number.isNaN(value)) {
    return '—';
  }
  const formatted = formatDurationMs(Math.abs(value));
  if (value > 0) return `+${formatted}`;
  if (value < 0) return `-${formatted}`;
  return formatted;
}

function formatSignedPercent(value: number | null | undefined): string {
  if (value === null || value === undefined || Number.isNaN(value)) {
    return '—';
  }
  const formatted = formatPercent(Math.abs(value));
  if (value > 0) return `+${formatted}`;
  if (value < 0) return `-${formatted}`;
  return formatted;
}

function completionLabel(status: string): string {
  if (status === 'completed') return '已完成';
  if (status === 'incomplete') return '未完成';
  return '未知';
}

function errorText(err: unknown): string {
  if (err instanceof Error && err.message) {
    return err.message;
  }
  return String(err);
}

export const ExperimentsPage: React.FC = () => {
  const [status, setStatus] = useState<ModuleStatus | null>(null);
  const [statusError, setStatusError] = useState<string | null>(null);
  const [loadingStatus, setLoadingStatus] = useState(true);
  const [busy, setBusy] = useState(false);
  const [pageError, setPageError] = useState<string | null>(null);
  const [experiments, setExperiments] = useState<ExperimentListItem[]>([]);
  const [draft, setDraft] = useState<ExperimentDraft>(emptyDraft());
  const [comparison, setComparison] = useState<ComparisonResult | null>(null);
  const [pickerSide, setPickerSide] = useState<GroupSide>('a');
  const [search, setSearch] = useState('');
  const [agent, setAgent] = useState<AgentFilter>('all');
  const [undatedOnly, setUndatedOnly] = useState(false);
  const [cursor, setCursor] = useState<string | null>(null);
  const [cursorStack, setCursorStack] = useState<Array<string | null>>([null]);
  const [candidates, setCandidates] = useState<CandidatePage | null>(null);
  const [loadingCandidates, setLoadingCandidates] = useState(false);
  const [selectedIds, setSelectedIds] = useState<string[]>([]);
  const [sessionLookup, setSessionLookup] = useState<Record<string, CandidateSession>>({});

  const enabled = status?.enabled === true;

  const loadStatus = useCallback(async () => {
    setLoadingStatus(true);
    setStatusError(null);
    try {
      const next = await p1<ModuleStatus>(MODULE_NAME, 'get_status');
      setStatus(next);
    } catch (err) {
      setStatus(null);
      setStatusError(errorText(err));
    } finally {
      setLoadingStatus(false);
    }
  }, []);

  const loadExperiments = useCallback(async () => {
    const res = await p1<{ items: ExperimentListItem[] }>(MODULE_NAME, 'list_experiments');
    setExperiments(Array.isArray(res.items) ? res.items : []);
  }, []);

  const loadCandidates = useCallback(async () => {
    if (!enabled) return;
    setLoadingCandidates(true);
    try {
      const res = await p1<CandidatePage>(MODULE_NAME, 'list_candidate_sessions', {
        limit: PAGE_SIZE,
        cursor,
        filter: {
          search,
          agent,
          undatedOnly
        }
      });
      setCandidates(res);
      setSessionLookup((prev) => {
        const next = { ...prev };
        for (const item of res.items) {
          next[item.id] = item;
        }
        return next;
      });
    } catch (err) {
      setPageError(errorText(err));
    } finally {
      setLoadingCandidates(false);
    }
  }, [agent, cursor, enabled, search, undatedOnly]);

  useEffect(() => {
    void loadStatus();
  }, [loadStatus]);

  useEffect(() => {
    if (!enabled) {
      setExperiments([]);
      setCandidates(null);
      setComparison(null);
      return;
    }
    void loadExperiments().catch((err) => setPageError(errorText(err)));
  }, [enabled, loadExperiments]);

  useEffect(() => {
    if (!enabled) return;
    void loadCandidates();
  }, [enabled, loadCandidates]);

  const assignedIds = useMemo(() => {
    const ids = new Set<string>();
    for (const sample of draft.groupA.samples) ids.add(sample.sessionId);
    for (const sample of draft.groupB.samples) ids.add(sample.sessionId);
    return ids;
  }, [draft.groupA.samples, draft.groupB.samples]);

  const handleToggleEnabled = async (nextEnabled: boolean) => {
    setBusy(true);
    setPageError(null);
    try {
      const next = await p1<ModuleStatus>(MODULE_NAME, 'set_enabled', { enabled: nextEnabled });
      setStatus(next);
      if (!nextEnabled) {
        setDraft(emptyDraft());
        setComparison(null);
      }
    } catch (err) {
      setPageError(errorText(err));
    } finally {
      setBusy(false);
    }
  };

  const updateGroup = (side: GroupSide, patch: Partial<GroupDraft>) => {
    setDraft((prev) => ({
      ...prev,
      [side === 'a' ? 'groupA' : 'groupB']: {
        ...(side === 'a' ? prev.groupA : prev.groupB),
        ...patch
      }
    }));
  };

  const addSelectedToGroup = () => {
    const side = pickerSide;
    const current = side === 'a' ? draft.groupA.samples : draft.groupB.samples;
    const existing = new Set(current.map((item) => item.sessionId));
    const nextSamples = [...current];
    for (const sessionId of selectedIds) {
      if (assignedIds.has(sessionId) && !existing.has(sessionId)) {
        continue;
      }
      if (!existing.has(sessionId)) {
        nextSamples.push({ sessionId, completionStatus: 'unknown' });
        existing.add(sessionId);
      }
    }
    updateGroup(side, { samples: nextSamples });
    setSelectedIds([]);
  };

  const removeSample = (side: GroupSide, sessionId: string) => {
    const current = side === 'a' ? draft.groupA.samples : draft.groupB.samples;
    updateGroup(side, { samples: current.filter((item) => item.sessionId !== sessionId) });
  };

  const changeCompletion = (side: GroupSide, sessionId: string, completionStatus: CompletionStatus) => {
    const current = side === 'a' ? draft.groupA.samples : draft.groupB.samples;
    updateGroup(side, {
      samples: current.map((item) => (item.sessionId === sessionId ? { ...item, completionStatus } : item))
    });
  };

  const handleSave = async () => {
    setBusy(true);
    setPageError(null);
    try {
      const saved = await p1<LoadedExperiment>(MODULE_NAME, 'save_experiment', {
        id: draft.id,
        name: draft.name,
        taskLabel: draft.taskLabel,
        completionCriterion: draft.completionCriterion,
        notes: draft.notes,
        groupA: {
          configLabel: draft.groupA.configLabel,
          modelLabel: draft.groupA.modelLabel,
          modelVersion: draft.groupA.modelVersion,
          samples: draft.groupA.samples
        },
        groupB: {
          configLabel: draft.groupB.configLabel,
          modelLabel: draft.groupB.modelLabel,
          modelVersion: draft.groupB.modelVersion,
          samples: draft.groupB.samples
        }
      });
      applyLoaded(saved);
      await loadExperiments();
      await loadStatus();
    } catch (err) {
      setPageError(errorText(err));
    } finally {
      setBusy(false);
    }
  };

  const applyLoaded = (loaded: LoadedExperiment) => {
    const experiment = loaded.experiment;
    setDraft({
      id: experiment.id,
      name: experiment.name,
      taskLabel: experiment.taskLabel,
      completionCriterion: experiment.completionCriterion,
      notes: experiment.notes,
      groupA: {
        configLabel: experiment.groupA.configLabel,
        modelLabel: experiment.groupA.modelLabel ?? '',
        modelVersion: experiment.groupA.modelVersion ?? '',
        samples: experiment.groupA.samples.map((item) => ({
          sessionId: item.sessionId,
          completionStatus: (item.completionStatus as CompletionStatus) || 'unknown'
        }))
      },
      groupB: {
        configLabel: experiment.groupB.configLabel,
        modelLabel: experiment.groupB.modelLabel ?? '',
        modelVersion: experiment.groupB.modelVersion ?? '',
        samples: experiment.groupB.samples.map((item) => ({
          sessionId: item.sessionId,
          completionStatus: (item.completionStatus as CompletionStatus) || 'unknown'
        }))
      }
    });
    setComparison(loaded.comparison);
  };

  const handleOpen = async (experimentId: string) => {
    setBusy(true);
    setPageError(null);
    try {
      const loaded = await p1<LoadedExperiment>(MODULE_NAME, 'get_experiment', { experimentId });
      applyLoaded(loaded);
    } catch (err) {
      setPageError(errorText(err));
    } finally {
      setBusy(false);
    }
  };

  const handleDelete = async (experimentId: string) => {
    setBusy(true);
    setPageError(null);
    try {
      await p1<{ deleted: boolean }>(MODULE_NAME, 'delete_experiment', { experimentId });
      if (draft.id === experimentId) {
        setDraft(emptyDraft());
        setComparison(null);
      }
      await loadExperiments();
      await loadStatus();
    } catch (err) {
      setPageError(errorText(err));
    } finally {
      setBusy(false);
    }
  };

  const toggleSelected = (sessionId: string) => {
    setSelectedIds((prev) => (prev.includes(sessionId) ? prev.filter((id) => id !== sessionId) : [...prev, sessionId]));
  };

  const goNextPage = () => {
    if (!candidates?.nextCursor) return;
    setCursorStack((prev) => [...prev, candidates.nextCursor]);
    setCursor(candidates.nextCursor);
  };

  const goPrevPage = () => {
    if (cursorStack.length <= 1) return;
    const nextStack = cursorStack.slice(0, -1);
    setCursorStack(nextStack);
    setCursor(nextStack[nextStack.length - 1] ?? null);
  };

  const resetPaging = () => {
    setCursor(null);
    setCursorStack([null]);
  };

  if (loadingStatus) {
    return <div className="empty-state">正在读取对照实验开关与索引概况…</div>;
  }

  if (statusError || !status) {
    return (
      <div className="notice notice-err">
        无法读取对照实验状态：{statusError ?? '后端未返回数据'}。未使用占位统计。
      </div>
    );
  }

  return (
    <div className="stack">
      {pageError && <div className="notice notice-err">{pageError}</div>}

      <section className="card">
        <div className="card-header">
          <div>
            <h2 className="card-title">{status.preview.title}</h2>
            <div className="card-subtitle">P1 可选能力 · 默认关闭 · 仅使用已索引真实会话</div>
          </div>
          <span className={`badge ${enabled ? 'badge-ok' : 'badge-muted'}`}>{enabled ? '已启用' : '未启用'}</span>
        </div>
        <p style={{ marginTop: 0, color: 'var(--text-secondary)' }}>{status.preview.summary}</p>
        <div className="notice notice-info" style={{ marginBottom: 12 }}>
          {status.preview.privacy}
        </div>
        <div className="kpi-grid">
          <div className="kpi-card">
            <div className="kpi-label">已索引会话</div>
            <div className="kpi-value num">{formatUnknownNumber(status.sessionCount)}</div>
            <div className="kpi-foot">来自当前本地索引，不含模拟样本</div>
          </div>
          <div className="kpi-card">
            <div className="kpi-label">日期未知会话</div>
            <div className="kpi-value num">{formatUnknownNumber(status.undatedSessionCount)}</div>
            <div className="kpi-foot">未知日期保持未知，不编造时间</div>
          </div>
          <div className="kpi-card">
            <div className="kpi-label">已保存实验</div>
            <div className="kpi-value num">{formatUnknownNumber(status.experimentCount)}</div>
            <div className="kpi-foot">关闭开关后仍保留，重新启用可打开</div>
          </div>
          <div className="kpi-card">
            <div className="kpi-label">建议每组样本</div>
            <div className="kpi-value num">{formatUnknownNumber(status.minRecommendedSamples)}</div>
            <div className="kpi-foot">不足时不宣称收益</div>
          </div>
        </div>
        <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', marginBottom: 12 }}>
          {(['codex', 'cursor', 'antigravity'] as const).map((key) => (
            <span key={key} className="badge badge-info">
              {AGENT_LABELS[key]} {formatUnknownNumber(status.agentSessionCounts[key] ?? 0)}
            </span>
          ))}
        </div>
        <div className="grid-2">
          <div>
            <div className="card-title" style={{ marginBottom: 8 }}>
              不可比规则
            </div>
            <ul style={{ margin: 0, paddingLeft: 18, color: 'var(--text-secondary)' }}>
              {status.preview.rules.map((rule) => (
                <li key={rule} style={{ marginBottom: 6 }}>
                  {rule}
                </li>
              ))}
            </ul>
          </div>
          <div>
            <div className="card-title" style={{ marginBottom: 8 }}>
              启用步骤
            </div>
            <ol style={{ margin: 0, paddingLeft: 18, color: 'var(--text-secondary)' }}>
              {status.enableSteps.map((step) => (
                <li key={step} style={{ marginBottom: 6 }}>
                  {step}
                </li>
              ))}
            </ol>
          </div>
        </div>
        <div style={{ display: 'flex', gap: 8, marginTop: 16 }}>
          {!enabled ? (
            <button className="btn btn-primary" disabled={busy} onClick={() => void handleToggleEnabled(true)}>
              启用对照实验
            </button>
          ) : (
            <button className="btn" disabled={busy} onClick={() => void handleToggleEnabled(false)}>
              关闭对照实验
            </button>
          )}
          <button className="btn" disabled={busy} onClick={() => void loadStatus()}>
            刷新概况
          </button>
        </div>
      </section>

      {!enabled && (
        <div className="notice notice-warn">
          模块当前关闭。上方数字来自真实索引计数；启用前不会列出实验明细，也不会生成对比结论。
        </div>
      )}

      {enabled && (
        <>
          <section className="card">
            <div className="card-header">
              <div>
                <h2 className="card-title">已保存实验</h2>
                <div className="card-subtitle">可重开继续编辑，或删除本模块保存的对照定义</div>
              </div>
              <button
                className="btn btn-sm"
                onClick={() => {
                  setDraft(emptyDraft());
                  setComparison(null);
                }}
              >
                新建实验
              </button>
            </div>
            {experiments.length === 0 ? (
              <div className="empty-state">还没有保存的对照实验。</div>
            ) : (
              <div className="table-wrap">
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>名称</th>
                      <th>同类任务</th>
                      <th>完成判据</th>
                      <th className="right">样本数</th>
                      <th>更新时间</th>
                      <th>操作</th>
                    </tr>
                  </thead>
                  <tbody>
                    {experiments.map((item) => (
                      <tr key={item.id} className={draft.id === item.id ? 'selected' : ''}>
                        <td>{item.name}</td>
                        <td>{item.taskLabel}</td>
                        <td>{item.completionCriterion}</td>
                        <td className="right num">{formatUnknownNumber(item.sampleCount)}</td>
                        <td>{formatLocalTime(item.updatedUtc)}</td>
                        <td>
                          <div style={{ display: 'flex', gap: 6 }}>
                            <button className="btn btn-sm" disabled={busy} onClick={() => void handleOpen(item.id)}>
                              打开
                            </button>
                            <button className="btn btn-sm btn-danger" disabled={busy} onClick={() => void handleDelete(item.id)}>
                              删除
                            </button>
                          </div>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </section>

          <section className="card">
            <div className="card-header">
              <div>
                <h2 className="card-title">{draft.id ? '编辑实验' : '新建实验'}</h2>
                <div className="card-subtitle">人工确认同类任务后，再为两组标注配置、模型和完成状态</div>
              </div>
            </div>
            <div className="grid-2">
              <label className="filter-group">
                实验名称
                <input className="input" value={draft.name} onChange={(ev) => setDraft((prev) => ({ ...prev, name: ev.target.value }))} />
              </label>
              <label className="filter-group">
                同类任务
                <input
                  className="input"
                  value={draft.taskLabel}
                  onChange={(ev) => setDraft((prev) => ({ ...prev, taskLabel: ev.target.value }))}
                />
              </label>
              <label className="filter-group" style={{ gridColumn: '1 / -1' }}>
                完成判据
                <input
                  className="input"
                  style={{ flex: 1 }}
                  value={draft.completionCriterion}
                  onChange={(ev) => setDraft((prev) => ({ ...prev, completionCriterion: ev.target.value }))}
                />
              </label>
              <label className="filter-group" style={{ gridColumn: '1 / -1' }}>
                备注
                <input className="input" style={{ flex: 1 }} value={draft.notes} onChange={(ev) => setDraft((prev) => ({ ...prev, notes: ev.target.value }))} />
              </label>
            </div>
            <div className="grid-2" style={{ marginTop: 16 }}>
              {(['a', 'b'] as const).map((side) => {
                const group = side === 'a' ? draft.groupA : draft.groupB;
                return (
                  <div key={side} className="card" style={{ boxShadow: 'none' }}>
                    <div className="card-header">
                      <h3 className="card-title">{side === 'a' ? 'A 组' : 'B 组'}</h3>
                      <span className="badge badge-muted">{group.samples.length} 个样本</span>
                    </div>
                    <div className="stack" style={{ gap: 8 }}>
                      <label className="filter-group">
                        配置标签
                        <input className="input" value={group.configLabel} onChange={(ev) => updateGroup(side, { configLabel: ev.target.value })} />
                      </label>
                      <label className="filter-group">
                        模型
                        <input className="input" value={group.modelLabel} onChange={(ev) => updateGroup(side, { modelLabel: ev.target.value })} />
                      </label>
                      <label className="filter-group">
                        版本
                        <input className="input" value={group.modelVersion} onChange={(ev) => updateGroup(side, { modelVersion: ev.target.value })} />
                      </label>
                    </div>
                    {group.samples.length === 0 ? (
                      <div className="empty-state">尚未加入真实会话。</div>
                    ) : (
                      <div className="table-wrap" style={{ marginTop: 10 }}>
                        <table className="data-table">
                          <thead>
                            <tr>
                              <th>会话</th>
                              <th>完成状态</th>
                              <th></th>
                            </tr>
                          </thead>
                          <tbody>
                            {group.samples.map((sample) => {
                              const meta = sessionLookup[sample.sessionId];
                              return (
                                <tr key={sample.sessionId}>
                                  <td>
                                    <div className="mono">{meta?.externalId ?? sample.sessionId}</div>
                                    <div style={{ color: 'var(--text-muted)', fontSize: 12 }}>
                                      {meta ? `${AGENT_LABELS[meta.agent] ?? meta.agent} · ${meta.model ?? '模型未知'}` : '打开后按索引回读'}
                                      {meta?.dateUnknown ? ' · 日期未知' : ''}
                                    </div>
                                  </td>
                                  <td>
                                    <select
                                      className="select"
                                      value={sample.completionStatus}
                                      onChange={(ev) => changeCompletion(side, sample.sessionId, ev.target.value as CompletionStatus)}
                                    >
                                      <option value="unknown">未知</option>
                                      <option value="completed">已完成</option>
                                      <option value="incomplete">未完成</option>
                                    </select>
                                  </td>
                                  <td>
                                    <button className="btn btn-sm" onClick={() => removeSample(side, sample.sessionId)}>
                                      移除
                                    </button>
                                  </td>
                                </tr>
                              );
                            })}
                          </tbody>
                        </table>
                      </div>
                    )}
                    {group.samples.length > 0 && group.samples.length < MIN_RECOMMENDED_SAMPLES && (
                      <div className="notice notice-warn" style={{ marginTop: 10 }}>
                        当前 {group.samples.length} 个样本，少于建议的 {MIN_RECOMMENDED_SAMPLES} 个。
                      </div>
                    )}
                  </div>
                );
              })}
            </div>
            <div style={{ marginTop: 16 }}>
              <button className="btn btn-primary" disabled={busy} onClick={() => void handleSave()}>
                保存并计算对照
              </button>
            </div>
          </section>

          <section className="card">
            <div className="card-header">
              <div>
                <h2 className="card-title">选择真实会话样本</h2>
                <div className="card-subtitle">搜索、分页、多选后加入当前组。未知用量显示为 —，不会写成 0。</div>
              </div>
              <div style={{ display: 'flex', gap: 8 }}>
                <button className={`btn btn-sm ${pickerSide === 'a' ? 'btn-primary' : ''}`} onClick={() => setPickerSide('a')}>
                  加入 A 组
                </button>
                <button className={`btn btn-sm ${pickerSide === 'b' ? 'btn-primary' : ''}`} onClick={() => setPickerSide('b')}>
                  加入 B 组
                </button>
              </div>
            </div>
            <div className="filter-bar">
              <label className="filter-group">
                搜索
                <input
                  className="input"
                  value={search}
                  placeholder="会话标识 / 项目 / 模型"
                  onChange={(ev) => {
                    setSearch(ev.target.value);
                    resetPaging();
                  }}
                />
              </label>
              <label className="filter-group">
                客户端
                <select
                  className="select"
                  value={agent}
                  onChange={(ev) => {
                    setAgent(ev.target.value as AgentFilter);
                    resetPaging();
                  }}
                >
                  <option value="all">全部</option>
                  <option value="codex">Codex</option>
                  <option value="cursor">Cursor</option>
                  <option value="antigravity">Antigravity</option>
                </select>
              </label>
              <label className="filter-group">
                <input
                  type="checkbox"
                  checked={undatedOnly}
                  onChange={(ev) => {
                    setUndatedOnly(ev.target.checked);
                    resetPaging();
                  }}
                />
                仅日期未知
              </label>
              <button className="btn btn-sm" disabled={selectedIds.length === 0} onClick={addSelectedToGroup}>
                将已选 {selectedIds.length} 条加入 {pickerSide === 'a' ? 'A' : 'B'} 组
              </button>
            </div>
            {loadingCandidates ? (
              <div className="empty-state">正在分页读取已索引会话…</div>
            ) : !candidates || candidates.items.length === 0 ? (
              <div className="empty-state">当前筛选下没有可选用的真实会话。</div>
            ) : (
              <>
                <div className="table-wrap">
                  <table className="data-table">
                    <thead>
                      <tr>
                        <th></th>
                        <th>客户端</th>
                        <th>会话</th>
                        <th>项目</th>
                        <th>模型</th>
                        <th>开始时间</th>
                        <th className="right">输入</th>
                        <th className="right">输出</th>
                        <th>口径</th>
                      </tr>
                    </thead>
                    <tbody>
                      {candidates.items.map((item) => {
                        const taken = assignedIds.has(item.id);
                        return (
                          <tr key={item.id} className={selectedIds.includes(item.id) ? 'selected' : ''}>
                            <td>
                              <input
                                type="checkbox"
                                checked={selectedIds.includes(item.id)}
                                disabled={taken && !selectedIds.includes(item.id)}
                                onChange={() => toggleSelected(item.id)}
                              />
                            </td>
                            <td>{AGENT_LABELS[item.agent] ?? item.agent}</td>
                            <td className="mono">{item.externalId}</td>
                            <td>{item.projectKey ?? '—'}</td>
                            <td>{item.model ?? '—'}</td>
                            <td>{item.dateUnknown ? '日期未知' : formatLocalTime(item.startUtc)}</td>
                            <td className="right num">{item.usageUnknown ? '—' : formatUnknownNumber(item.knownTotalInput)}</td>
                            <td className="right num">{formatUnknownNumber(item.knownOutput)}</td>
                            <td>{item.inputSemantics === 'unknown' ? '未知' : item.inputSemantics}</td>
                          </tr>
                        );
                      })}
                    </tbody>
                  </table>
                </div>
                <div style={{ display: 'flex', justifyContent: 'space-between', marginTop: 10, alignItems: 'center' }}>
                  <span className="num" style={{ color: 'var(--text-muted)' }}>
                    共 {formatUnknownNumber(candidates.totalCount)} 条
                  </span>
                  <div style={{ display: 'flex', gap: 8 }}>
                    <button className="btn btn-sm" disabled={cursorStack.length <= 1} onClick={goPrevPage}>
                      上一页
                    </button>
                    <button className="btn btn-sm" disabled={!candidates.nextCursor} onClick={goNextPage}>
                      下一页
                    </button>
                  </div>
                </div>
              </>
            )}
          </section>

          {comparison && <ComparisonPanel comparison={comparison} />}
        </>
      )}
    </div>
  );
};

const ComparisonPanel: React.FC<{ comparison: ComparisonResult }> = ({ comparison }) => {
  return (
    <section className="card">
      <div className="card-header">
        <div>
          <h2 className="card-title">对照结果</h2>
          <div className="card-subtitle">
            任务「{comparison.taskLabel}」· 完成判据「{comparison.completionCriterion}」
          </div>
        </div>
        <span className={`badge ${comparison.comparable ? 'badge-ok' : 'badge-warn'}`}>
          {comparison.comparable ? '可观察差异' : '不可直接比较'}
        </span>
      </div>
      <div className={`notice ${comparison.comparable ? 'notice-info' : 'notice-warn'}`} style={{ marginBottom: 12 }}>
        {comparison.benefitNote}
        {comparison.canClaimBenefit ? '' : ' 本页不宣称优化收益。'}
      </div>
      {comparison.reasons.length > 0 && (
        <ul style={{ marginTop: 0, color: 'var(--text-secondary)' }}>
          {comparison.reasons.map((reason) => (
            <li key={`${reason.code}-${reason.message}`}>{reason.message}</li>
          ))}
        </ul>
      )}
      <div className="grid-2">
        <GroupStatsCard title="A 组" stats={comparison.groupA} />
        <GroupStatsCard title="B 组" stats={comparison.groupB} />
      </div>
      <div className="table-wrap" style={{ marginTop: 16 }}>
        <table className="data-table">
          <thead>
            <tr>
              <th>指标</th>
              <th className="right">A 中位数</th>
              <th className="right">B 中位数</th>
              <th className="right">差异（B−A）</th>
            </tr>
          </thead>
          <tbody>
            <tr>
              <td>输入</td>
              <td className="right num">{formatUnknownNumber(comparison.groupA.input.median)}</td>
              <td className="right num">{formatUnknownNumber(comparison.groupB.input.median)}</td>
              <td className="right num">{comparison.comparable ? formatSignedNumber(comparison.differences.inputMedian) : '—'}</td>
            </tr>
            <tr>
              <td>缓存读取</td>
              <td className="right num">{formatUnknownNumber(comparison.groupA.cache.median)}</td>
              <td className="right num">{formatUnknownNumber(comparison.groupB.cache.median)}</td>
              <td className="right num">{comparison.comparable ? formatSignedNumber(comparison.differences.cacheMedian) : '—'}</td>
            </tr>
            <tr>
              <td>输出</td>
              <td className="right num">{formatUnknownNumber(comparison.groupA.output.median)}</td>
              <td className="right num">{formatUnknownNumber(comparison.groupB.output.median)}</td>
              <td className="right num">{comparison.comparable ? formatSignedNumber(comparison.differences.outputMedian) : '—'}</td>
            </tr>
            <tr>
              <td>耗时</td>
              <td className="right num">{formatUnknownDuration(comparison.groupA.duration.median)}</td>
              <td className="right num">{formatUnknownDuration(comparison.groupB.duration.median)}</td>
              <td className="right num">{comparison.comparable ? formatSignedDuration(comparison.differences.durationMedian) : '—'}</td>
            </tr>
            <tr>
              <td>完成率</td>
              <td className="right num">{formatPercent(comparison.groupA.completionRate)}</td>
              <td className="right num">{formatPercent(comparison.groupB.completionRate)}</td>
              <td className="right num">{comparison.comparable ? formatSignedPercent(comparison.differences.completionRate) : '—'}</td>
            </tr>
          </tbody>
        </table>
      </div>
    </section>
  );
};

const GroupStatsCard: React.FC<{ title: string; stats: GroupStats }> = ({ title, stats }) => {
  return (
    <div className="card" style={{ boxShadow: 'none' }}>
      <div className="card-header">
        <h3 className="card-title">{title}</h3>
        <span className="badge badge-muted">{stats.configLabel}</span>
      </div>
      <div className="kpi-grid" style={{ gridTemplateColumns: 'repeat(2, minmax(0, 1fr))' }}>
        <div className="kpi-card">
          <div className="kpi-label">样本数 / 有效数</div>
          <div className="kpi-value num">
            {formatUnknownNumber(stats.sampleCount)} / {formatUnknownNumber(stats.validSessionCount)}
          </div>
        </div>
        <div className="kpi-card">
          <div className="kpi-label">完成率</div>
          <div className={`kpi-value num ${stats.completionRate === null ? 'unknown' : ''}`}>{formatPercent(stats.completionRate)}</div>
          <div className="kpi-foot">
            完成 {stats.completedCount} · 未完成 {stats.incompleteCount} · 未知 {stats.unknownCompletionCount}
          </div>
        </div>
        <div className="kpi-card">
          <div className="kpi-label">输入中位数</div>
          <div className={`kpi-value num ${stats.input.median === null ? 'unknown' : ''}`}>{formatUnknownNumber(stats.input.median)}</div>
          <div className="kpi-foot">
            有效 {stats.input.validCount} · 离散 IQR {formatUnknownNumber(stats.input.dispersionIqr)}
          </div>
        </div>
        <div className="kpi-card">
          <div className="kpi-label">耗时中位数</div>
          <div className={`kpi-value num ${stats.duration.median === null ? 'unknown' : ''}`}>
            {formatUnknownDuration(stats.duration.median)}
          </div>
          <div className="kpi-foot">日期未知 {stats.undatedCount} · 离散 IQR {formatUnknownDuration(stats.duration.dispersionIqr)}</div>
        </div>
      </div>
      <div style={{ color: 'var(--text-secondary)', fontSize: 12.5 }}>
        观察模型：{stats.observedModels.length > 0 ? stats.observedModels.join('、') : '—'}
        <br />
        适配器版本：{stats.observedVersions.length > 0 ? stats.observedVersions.join('、') : '—'}
        <br />
        用量口径：{stats.semanticsSet.length > 0 ? stats.semanticsSet.join('、') : '未知'}
        <br />
        标注模型 / 版本：{stats.declaredModel ?? '—'} / {stats.declaredVersion ?? '—'}
      </div>
      <div className="table-wrap" style={{ marginTop: 10 }}>
        <table className="data-table">
          <thead>
            <tr>
              <th>样本</th>
              <th>完成</th>
              <th className="right">输入</th>
              <th>日期</th>
            </tr>
          </thead>
          <tbody>
            {stats.samples.map((sample) => (
              <tr key={sample.sessionId}>
                <td>
                  <div className="mono">{sample.sessionId}</div>
                  <div style={{ color: 'var(--text-muted)', fontSize: 12 }}>
                    {sample.present ? `${sample.agent ?? '—'} · ${sample.model ?? '模型未知'}` : '索引中已不存在'}
                  </div>
                </td>
                <td>{completionLabel(sample.completionStatus)}</td>
                <td className="right num">{formatUnknownNumber(sample.inputTokens)}</td>
                <td>{sample.dateUnknown ? '日期未知' : formatLocalTime(sample.startUtc)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );
};
