import React, { useCallback, useEffect, useRef, useState } from 'react';
import { AGENT_DISPLAY_NAMES, ISSUE_CODE_LABELS } from '../../shared/constants';
import { formatLocalTime, formatNumber } from '../../shared/format';
import type { AgentType, DiagnosticsSummary, ProbeCandidate, ScanRangeMode } from '../../shared/types';
import { getBridge } from '../api/client';
import { AgentBadge, CapabilityBadge, SourceStateBadge } from '../components/Badge';
import { IndexMaintenanceCard } from '../components/IndexMaintenanceCard';

interface SourcesDiagnosticsPageProps {
  refreshTick: number;
  onChanged: () => void;
}

export const SourcesDiagnosticsPage: React.FC<SourcesDiagnosticsPageProps> = ({ refreshTick, onChanged }) => {
  const [diag, setDiag] = useState<DiagnosticsSummary | null>(null);
  const [candidates, setCandidates] = useState<ProbeCandidate[] | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [purgeSourceId, setPurgeSourceId] = useState<string>('all');
  const [purgePause, setPurgePause] = useState<boolean>(true);
  const [confirmPurgeOpen, setConfirmPurgeOpen] = useState<boolean>(false);
  const loadingRef = useRef(false);
  const queuedLoadRef = useRef(false);

  const load = useCallback(() => {
    if (loadingRef.current) {
      queuedLoadRef.current = true;
      return;
    }
    loadingRef.current = true;
    getBridge()
      .queryDiagnostics()
      .then((res) => setDiag(res))
      .catch((err) => setError(err instanceof Error ? err.message : String(err)))
      .finally(() => {
        loadingRef.current = false;
        if (queuedLoadRef.current) {
          queuedLoadRef.current = false;
          load();
        }
      });
  }, []);

  useEffect(() => {
    load();
  }, [load, refreshTick]);

  const handleProbe = async () => {
    setBusyId('probe');
    setError(null);
    try {
      const list = await getBridge().probeSources(['codex', 'cursor', 'antigravity']);
      setCandidates(list);
      setNotice('已完成三端候选目录探测（仅检查路径与文件元数据，授权前不读取内容）。');
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyId(null);
    }
  };

  const handleManualPick = async (agent: AgentType) => {
    setBusyId(`pick_${agent}`);
    setError(null);
    try {
      const picked = await getBridge().pickDirectory();
      if (picked.cancelled || !picked.authToken) return;
      await getBridge().registerSource({
        authToken: picked.authToken,
        agent,
        scanRangeMode: 'last_30_days',
        rootAlias: `${AGENT_DISPLAY_NAMES[agent]} · ${picked.displayAlias ?? '自定义目录'}`
      });
      setNotice(`已授权并启动后台索引 ${AGENT_DISPLAY_NAMES[agent]} 目录，可在顶部查看进度或暂停/取消。`);
      onChanged();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyId(null);
    }
  };

  const handleAuthorizeProbe = async (c: ProbeCandidate) => {
    setBusyId(c.probeToken);
    setError(null);
    try {
      await getBridge().registerSource({
        authToken: c.probeToken,
        agent: c.agent,
        scanRangeMode: 'last_30_days',
        rootAlias: c.rootAlias
      });
      setNotice(`已授权并启动后台索引：${c.rootAlias}，可在顶部查看进度或暂停/取消。`);
      onChanged();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyId(null);
    }
  };

  const handleTestRead = async (sourceId: string) => {
    setBusyId(`test_${sourceId}`);
    setError(null);
    try {
      const res = await getBridge().testReadSource(sourceId);
      setNotice(
        res.error
          ? `试读失败：${res.error}`
          : `试读通过：目录存在，发现 ${res.readableFiles} 个匹配文件${res.sampleFileAliases.length > 0 ? `（示例：${res.sampleFileAliases.slice(0, 2).join(', ')}）` : ''}`
      );
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyId(null);
    }
  };

  const handleScan = async (sourceId: string, rebuild: boolean) => {
    setBusyId(`${rebuild ? 'rebuild' : 'scan'}_${sourceId}`);
    setError(null);
    try {
      await getBridge().scanSource(sourceId, rebuild);
      setNotice(
        rebuild
          ? '已启动后台索引重建（将清理旧版副本/分片与历史误报诊断），完成后自动刷新视图。'
          : '已启动后台增量扫描，可在顶部进度条查看进度、暂停或取消。'
      );
      onChanged();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyId(null);
    }
  };

  const handlePauseToggle = async (sourceId: string, currentlyPaused: boolean) => {
    setBusyId(`pause_${sourceId}`);
    try {
      await getBridge().setSourcePaused(sourceId, !currentlyPaused);
      setNotice(currentlyPaused ? '已恢复该来源增量采集。' : '已暂停该来源增量采集。');
      load();
      onChanged();
    } finally {
      setBusyId(null);
    }
  };

  const handleRangeChange = async (sourceId: string, mode: ScanRangeMode) => {
    await getBridge().updateSourceRange(sourceId, mode);
    setNotice(`已切换扫描范围为「${mode === 'all' ? '全量历史' : '最近 30 天'}」，可点击重新扫描立即生效。`);
    load();
  };

  const handleRemove = async (sourceId: string) => {
    setBusyId(`rm_${sourceId}`);
    try {
      await getBridge().removeSource(sourceId);
      setNotice('已移除该数据源的本地索引（原始客户端日志文件未被修改或删除）。');
      load();
      onChanged();
    } finally {
      setBusyId(null);
    }
  };

  const handleExportDiagnosticBundle = async () => {
    setError(null);
    try {
      const picked = await getBridge().pickExportPath(
        'json',
        `agentlens-diagnostics-${new Date().toISOString().slice(0, 10)}.json`
      );
      if (picked.cancelled || !picked.targetFileToken) return;
      const res = await getBridge().exportDiagnosticBundle(picked.targetFileToken);
      setNotice(
        `已导出无正文诊断包：${res.outputPathAlias}（包含 ${res.issueCount} 条计数诊断，不含数据库、完整本地路径或消息原文）。`
      );
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleExecutePurge = async () => {
    setBusyId('purge');
    setError(null);
    try {
      const res = await getBridge().purgeIndex({
        sourceId: purgeSourceId,
        pauseIngestion: purgePause,
        confirmationToken: 'CONFIRM_PURGE'
      });
      setConfirmPurgeOpen(false);
      setNotice(
        `清理完成：删除 ${res.deletedEvents} 条事件索引、${res.deletedSessions} 个会话索引；已记录排除规则防止重启复现，原始客户端文件保持原样。`
      );
      load();
      onChanged();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyId(null);
    }
  };

  return (
    <div className="stack">
      {notice && <div className="notice notice-info">{notice}</div>}
      {error && <div className="notice notice-err">{error}</div>}

      {/* Top actions: Add / Probe */}
      <div className="card">
        <div className="card-header">
          <div>
            <h3 className="card-title">数据源授权与目录探测</h3>
            <div className="card-subtitle">
              所有路径经真实物理目录边界校验，拦截跳出根目录的符号链接；移除或清理索引绝不删除客户端源文件
            </div>
          </div>
          <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
            <button className="btn btn-primary" disabled={busyId === 'probe'} onClick={handleProbe}>
              {busyId === 'probe' ? '探测中...' : '探测三端默认目录'}
            </button>
            <button className="btn" onClick={() => handleManualPick('codex')}>
              + 手选 Codex
            </button>
            <button className="btn" onClick={() => handleManualPick('cursor')}>
              + 手选 Cursor
            </button>
            <button className="btn" onClick={() => handleManualPick('antigravity')}>
              + 手选 Antigravity
            </button>
          </div>
        </div>

        {candidates && (
          <div className="table-wrap" style={{ marginTop: 8 }}>
            <table className="data-table">
              <thead>
                <tr>
                  <th>客户端</th>
                  <th>候选路径</th>
                  <th>存在性</th>
                  <th className="right">匹配文件</th>
                  <th>最近写入</th>
                  <th>能力</th>
                  <th className="right">操作</th>
                </tr>
              </thead>
              <tbody>
                {candidates.map((c) => (
                  <tr key={c.probeToken}>
                    <td>
                      <AgentBadge agent={c.agent} />
                    </td>
                    <td>
                      <div style={{ fontWeight: 600 }}>{c.variant}</div>
                      <div className="mono" style={{ color: 'var(--text-muted)' }}>
                        {c.displayPath}
                      </div>
                    </td>
                    <td>
                      <span className={`badge ${c.exists ? 'badge-ok' : 'badge-muted'}`}>
                        {c.exists ? '已发现' : '不存在'}
                      </span>
                    </td>
                    <td className="right num">{formatNumber(c.matchedFileCount)}</td>
                    <td className="num">{c.latestMtimeUtc ? formatLocalTime(c.latestMtimeUtc) : '—'}</td>
                    <td>
                      <CapabilityBadge state={c.capabilitySummary} />
                    </td>
                    <td className="right">
                      <button
                        className="btn btn-sm btn-primary"
                        disabled={!c.exists || busyId === c.probeToken}
                        onClick={() => handleAuthorizeProbe(c)}
                      >
                        授权接入
                      </button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </div>

      {/* Registered sources & capability matrix */}
      <div className="card">
        <div className="card-header">
          <div>
            <h3 className="card-title">已授权数据源与能力矩阵 ({diag?.sources.length ?? 0})</h3>
            <div className="card-subtitle">每个来源可独立试读、增量扫描、重建、暂停或移除索引</div>
          </div>
        </div>

        {!diag || diag.sources.length === 0 ? (
          <div className="empty-state">尚未登记任何数据源，请点击上方按钮探测或手动授权目录。</div>
        ) : (
          <div className="stack" style={{ gap: 12 }}>
            {diag.sources.map((src) => (
              <div
                key={src.id}
                style={{
                  border: '1px solid var(--border)',
                  borderRadius: 10,
                  padding: 14,
                  background: '#fcfdff'
                }}
              >
                <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'flex-start', gap: 12, flexWrap: 'wrap' }}>
                  <div>
                    <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                      <AgentBadge agent={src.agent} />
                      <strong style={{ fontSize: 14 }}>{src.rootAlias}</strong>
                      <SourceStateBadge state={src.state} />
                      <span className="mono" style={{ color: 'var(--text-muted)' }}>
                        {src.adapterVersion}
                      </span>
                    </div>
                    <div style={{ fontSize: 12, color: 'var(--text-secondary)', marginTop: 6 }} className="num">
                      文件 {src.fileCount} · 会话 {src.sessionCount} · 事件 {src.eventCount} · 诊断 {src.issueCount} · 上次成功：
                      {src.lastSuccessUtc ? formatLocalTime(src.lastSuccessUtc) : '—'}
                    </div>
                    {src.lastError && (
                      <div style={{ fontSize: 12, color: 'var(--err-text)', marginTop: 4 }}>
                        最近错误：{src.lastError}
                      </div>
                    )}
                    {src.rebuildRecommended && src.rebuildReason && (
                      <div
                        className="notice notice-warn"
                        style={{
                          marginTop: 8,
                          padding: '8px 10px',
                          fontSize: 12,
                          display: 'flex',
                          alignItems: 'center',
                          justifyContent: 'space-between',
                          gap: 10,
                          flexWrap: 'wrap'
                        }}
                      >
                        <span>
                          <strong>建议重建索引：</strong>
                          {src.rebuildReason}
                        </span>
                        <button
                          className="btn btn-sm btn-primary"
                          disabled={busyId === `rebuild_${src.id}`}
                          onClick={() => handleScan(src.id, true)}
                        >
                          立即重建索引
                        </button>
                      </div>
                    )}
                  </div>

                  <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap', alignItems: 'center' }}>
                    <select
                      className="select"
                      style={{ height: 28, fontSize: 12 }}
                      value={src.scanRangeMode}
                      onChange={(e) => handleRangeChange(src.id, e.target.value as ScanRangeMode)}
                    >
                      <option value="last_30_days">最近 30 天</option>
                      <option value="all">全量历史</option>
                    </select>
                    <button className="btn btn-sm" onClick={() => handleTestRead(src.id)}>
                      试读
                    </button>
                    <button
                      className="btn btn-sm"
                      disabled={busyId === `scan_${src.id}`}
                      onClick={() => handleScan(src.id, false)}
                    >
                      增量扫描
                    </button>
                    <button
                      className="btn btn-sm"
                      disabled={busyId === `rebuild_${src.id}`}
                      onClick={() => handleScan(src.id, true)}
                    >
                      重建索引
                    </button>
                    <button
                      className="btn btn-sm"
                      onClick={() => handlePauseToggle(src.id, src.state === 'paused')}
                    >
                      {src.state === 'paused' ? '恢复采集' : '暂停采集'}
                    </button>
                    <button className="btn btn-sm btn-danger" onClick={() => handleRemove(src.id)}>
                      移除索引
                    </button>
                  </div>
                </div>

                {/* Capability matrix */}
                <div
                  style={{
                    display: 'grid',
                    gridTemplateColumns: 'repeat(6, minmax(0, 1fr))',
                    gap: 8,
                    marginTop: 10,
                    paddingTop: 10,
                    borderTop: '1px solid #eef2f7',
                    fontSize: 11.5
                  }}
                >
                  <div>
                    <div style={{ color: 'var(--text-muted)', marginBottom: 4 }}>历史与增量</div>
                    <CapabilityBadge state={src.capabilities.historyAndIncremental} />
                  </div>
                  <div>
                    <div style={{ color: 'var(--text-muted)', marginBottom: 4 }}>轮次与请求</div>
                    <CapabilityBadge state={src.capabilities.turnsAndRequests} />
                  </div>
                  <div>
                    <div style={{ color: 'var(--text-muted)', marginBottom: 4 }}>用量计量</div>
                    <CapabilityBadge state={src.capabilities.usageMetrics} />
                  </div>
                  <div>
                    <div style={{ color: 'var(--text-muted)', marginBottom: 4 }}>工具与 MCP</div>
                    <CapabilityBadge state={src.capabilities.toolsAndMcp} />
                  </div>
                  <div>
                    <div style={{ color: 'var(--text-muted)', marginBottom: 4 }}>上下文窗口</div>
                    <CapabilityBadge state={src.capabilities.contextWindow} />
                  </div>
                  <div>
                    <div style={{ color: 'var(--text-muted)', marginBottom: 4 }}>Skills 与文件</div>
                    <CapabilityBadge state={src.capabilities.skillsAndFiles} />
                  </div>
                </div>
              </div>
            ))}
          </div>
        )}
      </div>

      {/* Diagnostics */}
      <div className="card">
        <div className="card-header">
          <div>
            <h3 className="card-title">采集诊断与异常统计 ({diag?.totalIssues ?? 0})</h3>
            <div className="card-subtitle">仅记录无正文的错误码、文件别名与字节偏移，支持导出脱敏诊断包</div>
          </div>
          <button className="btn btn-sm" onClick={handleExportDiagnosticBundle}>
            导出无正文诊断包 (JSON)
          </button>
        </div>

        {diag && Object.keys(diag.byCode).length > 0 && (
          <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8, marginBottom: 12 }}>
            {Object.entries(diag.byCode).map(([code, cnt]) => (
              <span key={code} className="badge badge-warn">
                {ISSUE_CODE_LABELS[code as keyof typeof ISSUE_CODE_LABELS]?.label ?? code}：{cnt}
              </span>
            ))}
          </div>
        )}

        {!diag || diag.issues.length === 0 ? (
          <div className="empty-state">当前无采集异常或解析告警</div>
        ) : (
          <div className="table-wrap">
            <table className="data-table">
              <thead>
                <tr>
                  <th>错误码</th>
                  <th>客户端</th>
                  <th>文件别名 / 偏移</th>
                  <th className="right">次数</th>
                  <th>说明与修复提示</th>
                  <th>最近发生</th>
                </tr>
              </thead>
              <tbody>
                {diag.issues.map((iss) => (
                  <tr key={iss.id}>
                    <td>
                      <span className="badge badge-warn">{iss.code}</span>
                    </td>
                    <td>
                      <AgentBadge agent={iss.agent} />
                    </td>
                    <td className="mono">
                      {iss.fileAlias || '—'}
                      {iss.offset !== null ? ` @${iss.offset}` : ''}
                    </td>
                    <td className="right num">{iss.count}</td>
                    <td>
                      <div style={{ fontSize: 12.5 }}>{iss.message}</div>
                      <div style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>{iss.repairHint}</div>
                    </td>
                    <td className="num" style={{ fontSize: 12 }}>
                      {formatLocalTime(iss.lastSeenUtc)}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </div>

      <IndexMaintenanceCard refreshTick={refreshTick} />

      {/* Data cleanup / purge */}
      <div className="card" style={{ borderColor: '#fecaca' }}>
        <div className="card-header">
          <div>
            <h3 className="card-title" style={{ color: '#991b1b' }}>
              本地索引清理与暂停采集
            </h3>
            <div className="card-subtitle">
              按来源或全部清空本地 SQLite 索引与聚合，并记录排除规则（重启后不自动复现）；客户端原始日志文件保持不动
            </div>
          </div>
        </div>
        <div style={{ display: 'flex', gap: 12, alignItems: 'center', flexWrap: 'wrap' }}>
          <label className="filter-group">
            <span>清理范围</span>
            <select className="select" value={purgeSourceId} onChange={(e) => setPurgeSourceId(e.target.value)}>
              <option value="all">全部已登记数据源</option>
              {diag?.sources.map((s) => (
                <option key={s.id} value={s.id}>
                  {s.rootAlias}
                </option>
              ))}
            </select>
          </label>
          <label className="filter-group" style={{ cursor: 'pointer' }}>
            <input type="checkbox" checked={purgePause} onChange={(e) => setPurgePause(e.target.checked)} />
            <span>清理后同步暂停采集</span>
          </label>

          {!confirmPurgeOpen ? (
            <button className="btn btn-danger" onClick={() => setConfirmPurgeOpen(true)}>
              清理选中索引...
            </button>
          ) : (
            <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
              <span style={{ fontSize: 12, color: '#991b1b', fontWeight: 600 }}>确认清空本地索引？（不删源文件）</span>
              <button
                className="btn btn-danger btn-sm"
                disabled={busyId === 'purge'}
                onClick={handleExecutePurge}
              >
                确认执行清理
              </button>
              <button className="btn btn-sm" onClick={() => setConfirmPurgeOpen(false)}>
                取消
              </button>
            </div>
          )}
        </div>
      </div>
    </div>
  );
};
