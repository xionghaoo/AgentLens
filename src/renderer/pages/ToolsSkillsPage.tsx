import React, { useEffect, useState } from 'react';
import { formatBytes, formatDurationMs, formatLocalTime, formatNumber, formatPercent } from '../../shared/format';
import { withQueryTimezone } from '../../shared/queryFilter';
import type {
  OptimizationRuleId,
  QueryFilter,
  ToolStatRow,
  ToolsAndSkillsResponse
} from '../../shared/types';
import { getBridge } from '../api/client';
import { AgentBadge } from '../components/Badge';
import { FilterBar } from '../components/FilterBar';

interface ToolsSkillsPageProps {
  filter: QueryFilter;
  onFilterChange: (next: QueryFilter) => void;
  projects: string[];
  models: string[];
  onJumpEvidence: (eventId: string) => void;
  onExport?: (format: 'csv' | 'json') => void;
  refreshTick: number;
}

export const ToolsSkillsPage: React.FC<ToolsSkillsPageProps> = ({
  filter,
  onFilterChange,
  projects,
  models,
  onJumpEvidence,
  onExport,
  refreshTick
}) => {
  const [tab, setTab] = useState<'mcp' | 'shell' | 'files' | 'skills'>('mcp');
  const [data, setData] = useState<ToolsAndSkillsResponse | null>(null);
  const [loading, setLoading] = useState(false);

  const loadData = () => {
    setLoading(true);
    getBridge()
      .queryToolsAndSkills(withQueryTimezone(filter))
      .then((res) => setData(res))
      .catch(() => {})
      .finally(() => setLoading(false));
  };

  useEffect(() => {
    loadData();
  }, [filter, refreshTick]);

  const handleToggleRule = async (ruleId: OptimizationRuleId, enabled: boolean) => {
    await getBridge().updateRuleSetting(ruleId, enabled);
    loadData();
  };

  const renderToolTable = (rows: ToolStatRow[], emptyMsg: string) => {
    if (rows.length === 0) return <div className="empty-state">{emptyMsg}</div>;
    return (
      <div className="table-wrap">
        <table className="data-table">
          <thead>
            <tr>
              <th>工具 / 服务</th>
              <th>客户端</th>
              <th>项目</th>
              <th className="right">总次数</th>
              <th className="right">已知成功率</th>
              <th className="right">失败 / 未知 / 孤立</th>
              <th className="right">耗时中位数</th>
              <th className="right">耗时 P95</th>
              <th className="right">平均结果长度</th>
              <th className="right">重复率</th>
              <th className="right">证据</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((r, i) => (
              <tr key={i}>
                <td>
                  <div className="mono" style={{ fontWeight: 600 }}>
                    {r.server ? `${r.server} / ${r.tool}` : r.tool}
                  </div>
                </td>
                <td>
                  <AgentBadge agent={r.agent} />
                </td>
                <td style={{ fontSize: 12, color: 'var(--text-secondary)' }}>{r.projectKey || '—'}</td>
                <td className="right num">{formatNumber(r.totalCalls)}</td>
                <td className="right num">{formatPercent(r.knownSuccessRate)}</td>
                <td className="right num">
                  <span style={{ color: r.failureCount > 0 ? 'var(--err-text)' : 'inherit' }}>{r.failureCount}</span> /{' '}
                  {r.unknownCount} / {r.orphanCount}
                </td>
                <td className="right num">{formatDurationMs(r.medianDurationMs)}</td>
                <td className="right num">{formatDurationMs(r.p95DurationMs)}</td>
                <td className="right num">{formatBytes(r.avgResultLength)}</td>
                <td className="right num">{formatPercent(r.repeatRate)}</td>
                <td className="right">
                  {r.sampleEventIds[0] && (
                    <button className="btn btn-sm" onClick={() => onJumpEvidence(r.sampleEventIds[0])}>
                      查看
                    </button>
                  )}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    );
  };

  return (
    <div className="stack">
      <FilterBar
        filter={filter}
        onChange={onFilterChange}
        projects={projects}
        models={models}
        onExport={onExport}
        exportCsvLabel="导出工具统计 CSV"
        exportJsonLabel="导出工具统计 JSON"
      />

      <div className="card">
        <div className="tabs">
          <button className={`tab-btn ${tab === 'mcp' ? 'active' : ''}`} onClick={() => setTab('mcp')}>
            MCP 服务 ({data?.mcpTools.length ?? 0})
          </button>
          <button className={`tab-btn ${tab === 'shell' ? 'active' : ''}`} onClick={() => setTab('shell')}>
            Shell 与内置工具 ({data?.shellAndBuiltinTools.length ?? 0})
          </button>
          <button className={`tab-btn ${tab === 'files' ? 'active' : ''}`} onClick={() => setTab('files')}>
            文件证据 ({data?.files.length ?? 0})
          </button>
          <button className={`tab-btn ${tab === 'skills' ? 'active' : ''}`} onClick={() => setTab('skills')}>
            Skills 技能证据 ({data?.skills.length ?? 0})
          </button>
        </div>

        {loading && !data && <div className="empty-state">加载工具与技能证据中...</div>}

        {data && tab === 'mcp' && renderToolTable(data.mcpTools, '当前筛选范围内暂未观测到 MCP 工具调用')}
        {data && tab === 'shell' && renderToolTable(data.shellAndBuiltinTools, '当前筛选范围内暂未观测到 Shell 或内置工具调用')}

        {data && (tab === 'files' || tab === 'skills') && (
          <div>
            <div className="notice notice-info" style={{ marginBottom: 12 }}>
              严格区分「目录出现」与「明确读取 / 显式调用」：仅出现在目录声明中的技能绝不虚构调用次数。
            </div>
            {(tab === 'files' ? data.files : data.skills).length === 0 ? (
              <div className="empty-state">暂无匹配的{tab === 'files' ? '文件' : '技能'}使用证据</div>
            ) : (
              <div className="table-wrap">
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>名称 / 脱敏路径</th>
                      <th>客户端</th>
                      <th>使用证据级别</th>
                      <th className="right">目录出现</th>
                      <th className="right">明确读取</th>
                      <th className="right">显式调用</th>
                      <th className="right">重复内容</th>
                      <th className="right">错误</th>
                      <th>最近出现</th>
                      <th className="right">证据</th>
                    </tr>
                  </thead>
                  <tbody>
                    {(tab === 'files' ? data.files : data.skills).map((row, idx) => (
                      <tr key={idx}>
                        <td>
                          <div className="mono" style={{ fontWeight: 600 }}>
                            {row.name}
                          </div>
                          <div style={{ fontSize: 11, color: 'var(--text-muted)' }}>{row.note}</div>
                        </td>
                        <td>
                          <AgentBadge agent={row.agent} />
                        </td>
                        <td>
                          <span
                            className={`badge ${
                              row.presenceStatus === 'directory_only' ? 'badge-muted' : 'badge-ok'
                            }`}
                          >
                            {row.presenceStatus === 'directory_only'
                              ? '仅目录可见'
                              : row.presenceStatus === 'explicit_read'
                                ? '明确读取'
                                : row.presenceStatus === 'explicit_invoke'
                                  ? '显式调用'
                                  : '读取且调用'}
                          </span>
                        </td>
                        <td className="right num">{row.directoryAppearances}</td>
                        <td className="right num">{row.explicitReadCount}</td>
                        <td className="right num">{row.explicitInvokeCount}</td>
                        <td className="right num">{row.duplicateContentCount}</td>
                        <td className="right num">{row.errorCount}</td>
                        <td className="num" style={{ fontSize: 12 }}>
                          {row.lastSeenUtc ? formatLocalTime(row.lastSeenUtc) : '—'}
                        </td>
                        <td className="right">
                          {row.sampleEventIds[0] && (
                            <button className="btn btn-sm" onClick={() => onJumpEvidence(row.sampleEventIds[0])}>
                              回溯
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
        )}
      </div>

      {/* FR-12 Optimization Clues */}
      <div className="card">
        <div className="card-header">
          <div>
            <h3 className="card-title">优化线索与规则控制 ({data?.clues.length ?? 0})</h3>
            <div className="card-subtitle">
              每条建议均可回溯到原始定位证据；支持按规则独立关闭，不同规则命中不累计宣称节省量
            </div>
          </div>
        </div>

        {data && (
          <div style={{ display: 'flex', flexWrap: 'wrap', gap: 10, marginBottom: 14 }}>
            {data.ruleSettings.map((rule) => (
              <label
                key={rule.ruleId}
                style={{
                  display: 'inline-flex',
                  alignItems: 'center',
                  gap: 6,
                  padding: '6px 10px',
                  borderRadius: 8,
                  border: '1px solid var(--border)',
                  background: rule.enabled ? '#f8fafc' : '#f1f5f9',
                  fontSize: 12,
                  cursor: 'pointer'
                }}
                title={rule.description}
              >
                <input
                  type="checkbox"
                  checked={rule.enabled}
                  onChange={(e) => handleToggleRule(rule.ruleId, e.target.checked)}
                />
                <span style={{ fontWeight: 600 }}>{rule.label}</span>
              </label>
            ))}
          </div>
        )}

        {data && data.clues.length === 0 ? (
          <div className="empty-state">当前启用的规则在筛选范围内未检出优化线索</div>
        ) : (
          <div className="stack" style={{ gap: 10 }}>
            {data?.clues.map((clue) => (
              <div
                key={clue.id}
                style={{
                  border: '1px solid var(--border)',
                  borderRadius: 10,
                  padding: '12px 14px',
                  display: 'flex',
                  justifyContent: 'space-between',
                  alignItems: 'flex-start',
                  gap: 14
                }}
              >
                <div>
                  <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                    <span className={`badge ${clue.severity === 'warning' ? 'badge-warn' : 'badge-info'}`}>
                      {clue.ruleId}
                    </span>
                    <AgentBadge agent={clue.agent} />
                    <strong style={{ fontSize: 13.5 }}>{clue.title}</strong>
                  </div>
                  <div style={{ marginTop: 6, fontSize: 12.5, color: 'var(--text-primary)' }}>
                    {clue.description}
                  </div>
                  <div style={{ marginTop: 4, fontSize: 11.5, color: 'var(--text-muted)' }}>
                    {clue.metricSummary} · {clue.limitationNote}
                  </div>
                </div>
                <div style={{ display: 'flex', flexDirection: 'column', gap: 6, flexShrink: 0 }}>
                  {clue.evidenceEventIds[0] && (
                    <button
                      className="btn btn-sm btn-primary"
                      onClick={() => onJumpEvidence(clue.evidenceEventIds[0])}
                    >
                      跳回证据 ({clue.evidenceEventIds.length})
                    </button>
                  )}
                  <button
                    className="btn btn-sm"
                    onClick={() => handleToggleRule(clue.ruleId, false)}
                  >
                    关闭此规则
                  </button>
                </div>
              </div>
            ))}
          </div>
        )}
      </div>
    </div>
  );
};
