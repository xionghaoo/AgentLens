import React, { useCallback, useEffect, useMemo, useState } from 'react';
import { formatLocalTime } from '../../shared/format';
import { p1 } from '../api/p1';

type ClientId = 'cursor' | 'antigravity';

interface HookState {
  enabled: boolean;
  defaultEnabled: boolean;
  cursorVersion: string;
  antigravityVersion: string;
  queueFiles: number;
  queueBytes: number;
  queueLimitBytes: number;
  queueLimitHours: number;
  enableSteps: string[];
  privacyNotes: string[];
}

interface VersionItem {
  client: string;
  versionId: string;
  label: string;
  formatKnown: boolean;
  locallyVerified: boolean;
}

interface PreviewResponse {
  client: string;
  versionId: string;
  formatKnown: boolean;
  locallyVerified: boolean;
  safeInstallAllowed: boolean;
  manualOnly: boolean;
  exePathAlias: string;
  snippet: unknown;
  manualMergeSteps: string[];
  checklist: string[];
  subscribedEvents: string[];
  privacyNotes: string[];
  configPathAlias: string;
}

interface HealthResponse {
  enabled: boolean;
  consumerStarted: boolean;
  queueFiles: number;
  queueBytes: number;
  queueLimitBytes: number;
  eventCount: number;
  linkedCount: number;
  overlayCount: number;
  gapCount: number;
  lastEventUtc: string | null;
  configHealth: unknown;
  mainAppRequiredForClient: boolean;
  notes: string[];
}

interface GroupEvent {
  client: string;
  conversationId: string | null;
  eventName: string;
  toolName: string | null;
  callId: string | null;
  linkLevel: string;
  overlayOnly: boolean;
  coverageStart: boolean;
  sessionStatus: string | null;
  occurredUtc: string | null;
  receivedUtc: string;
  linkedSessionId: string | null;
  linkedToolCallId: string | null;
  generationId: string | null;
  invocationNum: number | null;
  model: string | null;
  status: string | null;
  countedInMetrics: boolean;
}

interface GroupSession {
  client: string;
  conversationId: string;
  linkedSessionId: string | null;
  coverageStartUtc: string | null;
  lastEventUtc: string | null;
  loopEnded: boolean;
  sessionEnded: boolean;
  status: string;
  statusLabel: string;
}

interface OverlayEvent {
  client: string;
  eventName: string;
  conversationId: string | null;
  callId: string | null;
  toolName: string | null;
  receivedUtc: string;
  coverageStart: boolean;
  sessionStatus: string | null;
  linkLevel: string;
  countedInMetrics: boolean;
  note: string;
}

interface GapItem {
  id: string;
  reason: string;
  reasonLabel: string;
  droppedCount: number;
  droppedBytes: number;
  recordedUtc: string;
}

const CLIENT_LABELS: Record<ClientId, string> = {
  cursor: 'Cursor',
  antigravity: 'Antigravity'
};

function formatBytes(value: number): string {
  if (value < 1024) return `${value} B`;
  if (value < 1024 * 1024) return `${(value / 1024).toFixed(1)} KiB`;
  return `${(value / (1024 * 1024)).toFixed(2)} MiB`;
}

function statusText(value: string | null): string {
  if (!value) return '未观察到结束';
  if (value === 'loop_ended') return '执行循环已结束（对话未关闭）';
  if (value === 'ended') return '已观察到会话结束';
  if (value === 'unobserved_end') return '未观察到结束';
  return value;
}

export const HooksPage: React.FC = () => {
  const [state, setState] = useState<HookState | null>(null);
  const [versions, setVersions] = useState<VersionItem[]>([]);
  const [client, setClient] = useState<ClientId>('cursor');
  const [preview, setPreview] = useState<PreviewResponse | null>(null);
  const [health, setHealth] = useState<HealthResponse | null>(null);
  const [groups, setGroups] = useState<GroupEvent[]>([]);
  const [sessions, setSessions] = useState<GroupSession[]>([]);
  const [overlay, setOverlay] = useState<OverlayEvent[]>([]);
  const [gaps, setGaps] = useState<GapItem[]>([]);
  const [tab, setTab] = useState<'setup' | 'health' | 'groups' | 'overlay'>('setup');
  const [busy, setBusy] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [inspectConfig, setInspectConfig] = useState<boolean>(false);

  const selectedVersion = client === 'cursor' ? state?.cursorVersion ?? 'unknown' : state?.antigravityVersion ?? 'unknown';
  const clientVersions = useMemo(
    () => versions.filter((item) => item.client === client),
    [versions, client]
  );

  const loadAll = useCallback(async () => {
    setError(null);
    try {
      const [nextState, versionRes, groupRes, overlayRes, gapRes] = await Promise.all([
        p1<HookState>('hooks', 'get_state'),
        p1<{ versions: VersionItem[] }>('hooks', 'list_versions'),
        p1<{ events: GroupEvent[]; sessions: GroupSession[] }>('hooks', 'list_groups'),
        p1<{ events: OverlayEvent[] }>('hooks', 'list_overlay'),
        p1<{ gaps: GapItem[] }>('hooks', 'list_gaps')
      ]);
      setState(nextState);
      setVersions(versionRes.versions ?? []);
      setGroups(groupRes.events ?? []);
      setSessions(groupRes.sessions ?? []);
      setOverlay(overlayRes.events ?? []);
      setGaps(gapRes.gaps ?? []);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }, []);

  const loadPreview = useCallback(async (nextClient: ClientId, versionId: string) => {
    const nextPreview = await p1<PreviewResponse>('hooks', 'get_preview', {
      client: nextClient,
      versionId
    });
    setPreview(nextPreview);
  }, []);

  useEffect(() => {
    loadAll().catch(() => undefined);
  }, [loadAll]);

  useEffect(() => {
    if (!state) return;
    loadPreview(client, selectedVersion).catch((err) => {
      setError(err instanceof Error ? err.message : String(err));
    });
  }, [client, selectedVersion, state, loadPreview]);

  const runAction = async (label: string, work: () => Promise<void>) => {
    setBusy(label);
    setError(null);
    try {
      await work();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  const handleToggle = async (enabled: boolean) => {
    await runAction('toggle', async () => {
      await p1('hooks', 'set_enabled', { enabled });
      setNotice(enabled ? '已开启 Hook 辅助采集，开始消费本地队列。' : '已关闭 Hook 辅助采集。客户端配置未被改动。');
      await loadAll();
    });
  };

  const handleVersionChange = async (versionId: string) => {
    await runAction('version', async () => {
      await p1('hooks', 'set_client_version', { client, versionId });
      await loadAll();
      await loadPreview(client, versionId);
    });
  };

  const handleHealth = async () => {
    await runAction('health', async () => {
      const nextHealth = await p1<HealthResponse>('hooks', 'health_check', { inspectConfig });
      setHealth(nextHealth);
      await loadAll();
      setNotice('健康检查已完成。缺口、关联和覆盖视图均来自本地队列与数据库。');
    });
  };

  const handleInstall = async () => {
    await runAction('install', async () => {
      await p1('hooks', 'install', {
        client,
        versionId: selectedVersion,
        confirm: 'CONFIRM_INSTALL'
      });
      setNotice(`已按明确确认合并 ${CLIENT_LABELS[client]} 配置，并保留原有 Hook 顺序。`);
      await loadAll();
    });
  };

  const handleRemove = async () => {
    await runAction('remove', async () => {
      const result = await p1<{ removed: number; skippedModified: number; message: string }>('hooks', 'remove', {
        client,
        confirm: 'CONFIRM_REMOVE'
      });
      setNotice(result.message);
      await loadAll();
    });
  };

  return (
    <div className="stack">
      {error && <div className="notice notice-err">{error}</div>}
      {notice && <div className="notice notice-info">{notice}</div>}

      <div className="card">
        <div className="card-header">
          <div>
            <h3 className="card-title">可选 Hook 辅助采集</h3>
            <div className="card-subtitle">默认关闭。主程序退出后客户端仍应正常工作，无稳定 ID 的事件不计入原计量。</div>
          </div>
          <label style={{ display: 'flex', alignItems: 'center', gap: 8, fontSize: 13 }}>
            <input
              type="checkbox"
              checked={Boolean(state?.enabled)}
              disabled={busy !== null}
              onChange={(event) => handleToggle(event.target.checked)}
            />
            {state?.enabled ? '已启用' : '已关闭（默认）'}
          </label>
        </div>
        <div className="kpi-grid">
          <div className="kpi-card">
            <div className="kpi-label">模块状态</div>
            <div className="kpi-value">{state?.enabled ? '采集中' : '关闭'}</div>
            <div className="kpi-foot">独立持久开关，重启后保持</div>
          </div>
          <div className="kpi-card">
            <div className="kpi-label">队列文件</div>
            <div className="kpi-value">{state ? state.queueFiles : '—'}</div>
            <div className="kpi-foot">{state ? formatBytes(state.queueBytes) : '等待后端状态'}</div>
          </div>
          <div className="kpi-card">
            <div className="kpi-label">队列上限</div>
            <div className="kpi-value">{state ? formatBytes(state.queueLimitBytes) : '—'}</div>
            <div className="kpi-foot">或 {state?.queueLimitHours ?? 24} 小时，超出记缺口</div>
          </div>
          <div className="kpi-card">
            <div className="kpi-label">可见缺口</div>
            <div className={`kpi-value ${gaps.length === 0 ? '' : 'unknown'}`}>{gaps.length}</div>
            <div className="kpi-foot">队列满、过期或输入异常</div>
          </div>
        </div>
      </div>

      <div className="tabs">
        <button className={`tab-btn ${tab === 'setup' ? 'active' : ''}`} onClick={() => setTab('setup')}>预览与启用</button>
        <button className={`tab-btn ${tab === 'health' ? 'active' : ''}`} onClick={() => setTab('health')}>健康检查</button>
        <button className={`tab-btn ${tab === 'groups' ? 'active' : ''}`} onClick={() => setTab('groups')}>关联分组</button>
        <button className={`tab-btn ${tab === 'overlay' ? 'active' : ''}`} onClick={() => setTab('overlay')}>独立覆盖视图</button>
      </div>

      {tab === 'setup' && (
        <>
          <div className="grid-2">
            <div className="card">
              <div className="card-header">
                <div>
                  <h3 className="card-title">启用步骤</h3>
                  <div className="card-subtitle">先预览，再决定是否手动合并。未经明确操作不会改客户端。</div>
                </div>
              </div>
              <ol style={{ margin: 0, paddingLeft: 18, lineHeight: 1.7 }}>
                {(state?.enableSteps ?? []).map((step) => (
                  <li key={step}>{step}</li>
                ))}
              </ol>
              <div className="notice notice-warn" style={{ marginTop: 12 }}>
                {(state?.privacyNotes ?? []).join(' ')}
              </div>
            </div>
            <div className="card">
              <div className="card-header">
                <div>
                  <h3 className="card-title">客户端与版本</h3>
                  <div className="card-subtitle">无法验证版本时只提供手动合并及检查清单。</div>
                </div>
              </div>
              <div className="filter-bar">
                <div className="filter-group">
                  <span>客户端</span>
                  <select className="select" value={client} onChange={(event) => setClient(event.target.value as ClientId)}>
                    <option value="cursor">Cursor</option>
                    <option value="antigravity">Antigravity</option>
                  </select>
                </div>
                <div className="filter-group">
                  <span>版本</span>
                  <select
                    className="select"
                    value={selectedVersion}
                    onChange={(event) => handleVersionChange(event.target.value)}
                  >
                    {clientVersions.map((item) => (
                      <option key={item.versionId} value={item.versionId}>
                        {item.label}
                      </option>
                    ))}
                  </select>
                </div>
              </div>
              <div style={{ marginTop: 12, display: 'flex', gap: 8, flexWrap: 'wrap' }}>
                <span className={`badge ${preview?.locallyVerified ? 'badge-ok' : 'badge-warn'}`}>
                  {preview?.locallyVerified ? '版本已验证' : '版本未验证'}
                </span>
                <span className={`badge ${preview?.safeInstallAllowed ? 'badge-info' : 'badge-muted'}`}>
                  {preview?.safeInstallAllowed ? '可选择安全安装' : '仅手动合并'}
                </span>
                <span className="badge badge-muted">配置别名 {preview?.configPathAlias ?? '—'}</span>
              </div>
            </div>
          </div>

          <div className="card">
            <div className="card-header">
              <div>
                <h3 className="card-title">配置预览</h3>
                <div className="card-subtitle">
                  订阅事件：{(preview?.subscribedEvents ?? []).join('、') || '—'}。命令指向 {preview?.exePathAlias ?? 'AgentLens'}，不含提示词或路径正文。
                </div>
              </div>
            </div>
            <div className="preview-box">{preview ? JSON.stringify(preview.snippet, null, 2) : '正在读取后端预览…'}</div>
          </div>

          <div className="grid-2">
            <div className="card">
              <div className="card-header">
                <div>
                  <h3 className="card-title">手动合并说明</h3>
                  <div className="card-subtitle">保留已有 Hook 顺序及内容，只追加本工具命令。</div>
                </div>
              </div>
              <ol style={{ margin: 0, paddingLeft: 18, lineHeight: 1.7 }}>
                {(preview?.manualMergeSteps ?? []).map((step) => (
                  <li key={step}>{step}</li>
                ))}
              </ol>
            </div>
            <div className="card">
              <div className="card-header">
                <div>
                  <h3 className="card-title">检查清单</h3>
                  <div className="card-subtitle">安装或启用前逐项确认。</div>
                </div>
              </div>
              <ul style={{ margin: 0, paddingLeft: 18, lineHeight: 1.7 }}>
                {(preview?.checklist ?? []).map((item) => (
                  <li key={item}>{item}</li>
                ))}
              </ul>
              <div style={{ display: 'flex', gap: 8, marginTop: 14, flexWrap: 'wrap' }}>
                <button
                  className="btn btn-primary"
                  disabled={!preview?.safeInstallAllowed || busy !== null}
                  onClick={handleInstall}
                >
                  明确确认后安全安装
                </button>
                <button className="btn btn-danger" disabled={busy !== null} onClick={handleRemove}>
                  只移除未改动登记项
                </button>
              </div>
              {!preview?.safeInstallAllowed && (
                <div className="notice notice-warn" style={{ marginTop: 12 }}>
                  当前无法验证本机客户端版本，安全安装保持关闭。请按上方说明手动合并。
                </div>
              )}
            </div>
          </div>
        </>
      )}

      {tab === 'health' && (
        <div className="card">
          <div className="card-header">
            <div>
              <h3 className="card-title">健康检查</h3>
              <div className="card-subtitle">检查队列、消费、关联和缺口。读取客户端配置需另行勾选。</div>
            </div>
            <button className="btn btn-primary" disabled={busy !== null} onClick={handleHealth}>
              运行健康检查
            </button>
          </div>
          <label style={{ display: 'flex', alignItems: 'center', gap: 8, marginBottom: 12, fontSize: 13 }}>
            <input type="checkbox" checked={inspectConfig} onChange={(event) => setInspectConfig(event.target.checked)} />
            同时核对本工具登记的客户端配置（仅本次明确勾选后读取）
          </label>
          {!health && <div className="empty-state">尚未运行健康检查。</div>}
          {health && (
            <>
              <div className="kpi-grid">
                <div className="kpi-card">
                  <div className="kpi-label">已入库事件</div>
                  <div className="kpi-value">{health.eventCount}</div>
                  <div className="kpi-foot">关联 {health.linkedCount} · 覆盖 {health.overlayCount}</div>
                </div>
                <div className="kpi-card">
                  <div className="kpi-label">缺口</div>
                  <div className="kpi-value">{health.gapCount}</div>
                  <div className="kpi-foot">队列 {health.queueFiles} 个 / {formatBytes(health.queueBytes)}</div>
                </div>
                <div className="kpi-card">
                  <div className="kpi-label">最近事件</div>
                  <div className="kpi-value" style={{ fontSize: 16 }}>
                    {health.lastEventUtc ? formatLocalTime(health.lastEventUtc) : '—'}
                  </div>
                  <div className="kpi-foot">{health.lastEventUtc ? '来自本地队列消费' : '尚无 Hook 事件'}</div>
                </div>
                <div className="kpi-card">
                  <div className="kpi-label">客户端依赖主程序</div>
                  <div className="kpi-value">{health.mainAppRequiredForClient ? '是' : '否'}</div>
                  <div className="kpi-foot">收集器为独立短进程</div>
                </div>
              </div>
              <div className="notice notice-info">{health.notes.join(' ')}</div>
              {health.configHealth != null && (
                <div className="preview-box" style={{ marginTop: 12 }}>
                  {JSON.stringify(health.configHealth, null, 2)}
                </div>
              )}
            </>
          )}
          <div className="table-wrap" style={{ marginTop: 14 }}>
            <table className="data-table">
              <thead>
                <tr>
                  <th>缺口原因</th>
                  <th className="right">丢弃条数</th>
                  <th className="right">丢弃字节</th>
                  <th>记录时间</th>
                </tr>
              </thead>
              <tbody>
                {gaps.length === 0 && (
                  <tr>
                    <td colSpan={4}>当前没有已记录缺口。</td>
                  </tr>
                )}
                {gaps.map((gap) => (
                  <tr key={gap.id}>
                    <td>{gap.reasonLabel}</td>
                    <td className="right">{gap.droppedCount}</td>
                    <td className="right">{gap.droppedBytes}</td>
                    <td>{formatLocalTime(gap.recordedUtc)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </div>
      )}

      {tab === 'groups' && (
        <>
          <div className="card">
            <div className="card-header">
              <div>
                <h3 className="card-title">按会话分组</h3>
                <div className="card-subtitle">Antigravity 的 Stop 只表示执行循环结束，不会关闭整个对话。</div>
              </div>
            </div>
            {sessions.length === 0 ? (
              <div className="empty-state">还没有可分组的 Hook 会话。无稳定 ID 的事件请查看独立覆盖视图。</div>
            ) : (
              <div className="table-wrap">
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>客户端</th>
                      <th>会话标识</th>
                      <th>关联转录</th>
                      <th>状态</th>
                      <th>覆盖起点</th>
                      <th>最近事件</th>
                    </tr>
                  </thead>
                  <tbody>
                    {sessions.map((session) => (
                      <tr key={`${session.client}-${session.conversationId}`}>
                        <td>{session.client}</td>
                        <td className="mono">{session.conversationId}</td>
                        <td>{session.linkedSessionId ?? '仅 Hook，已标记覆盖起点'}</td>
                        <td>{session.statusLabel}</td>
                        <td>{session.coverageStartUtc ? formatLocalTime(session.coverageStartUtc) : '—'}</td>
                        <td>{session.lastEventUtc ? formatLocalTime(session.lastEventUtc) : '—'}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </div>
          <div className="card">
            <div className="card-header">
              <div>
                <h3 className="card-title">已关联事件</h3>
                <div className="card-subtitle">同一操作以转录为主事件，Hook 只补字段，次数不叠加。</div>
              </div>
            </div>
            {groups.length === 0 ? (
              <div className="empty-state">暂无已关联 Hook 事件。</div>
            ) : (
              <div className="table-wrap">
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>时间</th>
                      <th>客户端</th>
                      <th>事件</th>
                      <th>工具</th>
                      <th>调用 ID</th>
                      <th>关联</th>
                      <th>状态</th>
                      <th>计入原计量</th>
                    </tr>
                  </thead>
                  <tbody>
                    {groups.map((event, index) => (
                      <tr key={`${event.receivedUtc}-${index}`}>
                        <td>{formatLocalTime(event.occurredUtc || event.receivedUtc)}</td>
                        <td>{event.client}</td>
                        <td>{event.eventName}</td>
                        <td>{event.toolName ?? '—'}</td>
                        <td className="mono">{event.callId ?? '—'}</td>
                        <td>{event.linkLevel === 'exact' ? '精确' : event.linkLevel === 'inferred' ? '推断' : '未关联'}</td>
                        <td>{statusText(event.sessionStatus)}</td>
                        <td>{event.countedInMetrics ? '是' : '否'}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </div>
        </>
      )}

      {tab === 'overlay' && (
        <div className="card">
          <div className="card-header">
            <div>
              <h3 className="card-title">独立覆盖视图</h3>
              <div className="card-subtitle">没有稳定 ID 或尚未匹配转录的 Hook 事件只在这里展示，不与原计量叠加。</div>
            </div>
          </div>
          {overlay.length === 0 ? (
            <div className="empty-state">覆盖视图为空。</div>
          ) : (
            <div className="table-wrap">
              <table className="data-table">
                <thead>
                  <tr>
                    <th>接收时间</th>
                    <th>客户端</th>
                    <th>事件</th>
                    <th>工具</th>
                    <th>会话 / 调用</th>
                    <th>覆盖起点</th>
                    <th>说明</th>
                  </tr>
                </thead>
                <tbody>
                  {overlay.map((event, index) => (
                    <tr key={`${event.receivedUtc}-${index}`}>
                      <td>{formatLocalTime(event.receivedUtc)}</td>
                      <td>{event.client}</td>
                      <td>{event.eventName}</td>
                      <td>{event.toolName ?? '—'}</td>
                      <td className="mono">{event.conversationId || event.callId || '无稳定 ID'}</td>
                      <td>{event.coverageStart ? '是' : '—'}</td>
                      <td>{event.note}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </div>
      )}
    </div>
  );
};
