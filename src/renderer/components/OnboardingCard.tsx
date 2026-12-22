import React, { useState } from 'react';
import { AGENT_DISPLAY_NAMES } from '../../shared/constants';
import { formatLocalTime } from '../../shared/format';
import type { AgentType, ProbeCandidate, ScanRangeMode } from '../../shared/types';
import { getBridge } from '../api/client';
import { AgentBadge, CapabilityBadge } from './Badge';
import { ShieldIcon } from './Icons';

interface OnboardingCardProps {
  onSourceAdded: () => void;
}

export const OnboardingCard: React.FC<OnboardingCardProps> = ({ onSourceAdded }) => {
  const [candidates, setCandidates] = useState<ProbeCandidate[] | null>(null);
  const [probing, setProbing] = useState(false);
  const [busyKey, setBusyKey] = useState<string | null>(null);
  const [rangeMode, setRangeMode] = useState<ScanRangeMode>('last_30_days');
  const [message, setMessage] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const handleProbe = async () => {
    setProbing(true);
    setError(null);
    setMessage(null);
    try {
      const list = await getBridge().probeSources(['codex', 'cursor', 'antigravity']);
      setCandidates(list);
      setMessage('已完成三端候选目录元数据探测（未解析任何会话内容）。请勾选并授权需要接入的目录。');
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setProbing(false);
    }
  };

  const handleAuthorizeCandidate = async (c: ProbeCandidate) => {
    setBusyKey(c.probeToken);
    setError(null);
    try {
      await getBridge().registerSource({
        authToken: c.probeToken,
        agent: c.agent,
        scanRangeMode: rangeMode,
        rootAlias: c.rootAlias
      });
      setMessage(`已授权并启动索引：${c.rootAlias}`);
      onSourceAdded();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyKey(null);
    }
  };

  const handleManualPick = async (agent: AgentType) => {
    setBusyKey(`manual_${agent}`);
    setError(null);
    try {
      const picked = await getBridge().pickDirectory();
      if (picked.cancelled || !picked.authToken) return;
      await getBridge().registerSource({
        authToken: picked.authToken,
        agent,
        scanRangeMode: rangeMode,
        rootAlias: `${AGENT_DISPLAY_NAMES[agent]} · ${picked.displayAlias ?? '自定义目录'}`
      });
      setMessage(`已授权手动目录并开始扫描：${picked.displayAlias}`);
      onSourceAdded();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyKey(null);
    }
  };

  return (
    <div className="stack">
      <div className="card" style={{ padding: 24 }}>
        <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'flex-start', gap: 16, flexWrap: 'wrap' }}>
          <div>
            <div style={{ display: 'inline-flex', alignItems: 'center', gap: 6, color: 'var(--accent)', fontWeight: 600, fontSize: 12 }}>
              <ShieldIcon />
              <span>本地离线 · 默认不读未选目录 · 原文不落库</span>
            </div>
            <h2 style={{ margin: '8px 0 6px', fontSize: 19 }}>接入本地 AI Agent 日志目录</h2>
            <p style={{ margin: 0, color: 'var(--text-secondary)', maxWidth: 680 }}>
              AgentLens 不会展示模拟业务数据，也不会擅自读取未授权目录。请先探测本机候选路径，或通过 Windows 原生目录选择器为 Codex、Cursor、Antigravity 授权只读目录。
            </p>
          </div>
          <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
            <label className="filter-group">
              <span>首次扫描范围</span>
              <select
                className="select"
                value={rangeMode}
                onChange={(e) => setRangeMode(e.target.value as ScanRangeMode)}
              >
                <option value="last_30_days">最近 30 天修改文件（默认）</option>
                <option value="all">全量历史文件</option>
              </select>
            </label>
            <button className="btn btn-primary" disabled={probing} onClick={handleProbe}>
              {probing ? '探测中...' : '探测三端候选目录'}
            </button>
          </div>
        </div>

        <div className="grid-3" style={{ marginTop: 18 }}>
          {(['codex', 'cursor', 'antigravity'] as AgentType[]).map((agent) => (
            <div
              key={agent}
              style={{
                border: '1px solid var(--border)',
                borderRadius: 10,
                padding: 14,
                background: 'var(--surface-subtle)',
                display: 'flex',
                flexDirection: 'column',
                gap: 8
              }}
            >
              <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
                <AgentBadge agent={agent} />
                <span style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>手动目录授权</span>
              </div>
              <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
                {agent === 'codex' && '默认路径 ~/.codex/sessions/**/rollout-*.jsonl，支持请求明细与快照对账。'}
                {agent === 'cursor' && '默认路径 ~/.cursor/projects/*/agent-transcripts/**/*.jsonl，无用量保持未知。'}
                {agent === 'antigravity' && '默认路径 ~/.gemini/antigravity/brain/*/.../transcript.jsonl，独立保留原始字段。'}
              </div>
              <button
                className="btn btn-sm"
                style={{ marginTop: 'auto' }}
                disabled={busyKey === `manual_${agent}`}
                onClick={() => handleManualPick(agent)}
              >
                {busyKey === `manual_${agent}` ? '授权中...' : `手动选择 ${AGENT_DISPLAY_NAMES[agent]} 目录`}
              </button>
            </div>
          ))}
        </div>

        {message && (
          <div className="notice notice-info" style={{ marginTop: 14 }}>
            {message}
          </div>
        )}
        {error && (
          <div className="notice notice-err" style={{ marginTop: 14 }}>
            {error}
          </div>
        )}

        {candidates && (
          <div style={{ marginTop: 16 }}>
            <div style={{ fontWeight: 650, marginBottom: 8 }}>候选目录探测结果（仅元数据，尚未读取正文）</div>
            <div className="table-wrap">
              <table className="data-table">
                <thead>
                  <tr>
                    <th>客户端</th>
                    <th>变体与路径</th>
                    <th>状态</th>
                    <th className="right">匹配文件</th>
                    <th>最近写入</th>
                    <th>能力级别</th>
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
                        {c.exists ? (
                          <span className="badge badge-ok">目录存在</span>
                        ) : (
                          <span className="badge badge-muted">未检测到</span>
                        )}
                      </td>
                      <td className="right num">
                        {c.matchedFileCount !== null ? c.matchedFileCount : '—'}
                      </td>
                      <td className="num">
                        {c.latestMtimeUtc ? formatLocalTime(c.latestMtimeUtc) : '—'}
                      </td>
                      <td>
                        <CapabilityBadge state={c.capabilitySummary} />
                      </td>
                      <td className="right">
                        <button
                          className="btn btn-sm btn-primary"
                          disabled={!c.exists || busyKey === c.probeToken}
                          onClick={() => handleAuthorizeCandidate(c)}
                        >
                          {busyKey === c.probeToken ? '授权中...' : '授权并索引'}
                        </button>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </div>
        )}
      </div>
    </div>
  );
};
