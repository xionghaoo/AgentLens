import React, { useEffect, useMemo, useState } from 'react';
import type * as echarts from 'echarts';
import { formatLocalTime, formatMetric, formatNumber, formatPercent } from '../../shared/format';
import type { QueryFilter, UsageAnalyticsResponse } from '../../shared/types';
import { getBridge } from '../api/client';
import { AgentBadge, QualityBadge } from '../components/Badge';
import { EChartBox } from '../components/EChartBox';
import { FilterBar } from '../components/FilterBar';

interface UsagePageProps {
  filter: QueryFilter;
  onFilterChange: (next: QueryFilter) => void;
  projects: string[];
  models: string[];
  onJumpEvidence: (eventId: string) => void;
  onExport: (format: 'csv' | 'json') => void;
  refreshTick: number;
}

export const UsagePage: React.FC<UsagePageProps> = ({
  filter,
  onFilterChange,
  projects,
  models,
  onJumpEvidence,
  onExport,
  refreshTick
}) => {
  const [granularity, setGranularity] = useState<'day' | 'week' | 'month'>('day');
  const [groupBy, setGroupBy] = useState<'agent' | 'project' | 'model'>('agent');
  const [data, setData] = useState<UsageAnalyticsResponse | null>(null);
  const [loading, setLoading] = useState(false);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    getBridge()
      .queryUsage({ filter, granularity, groupBy })
      .then((res) => {
        if (!cancelled) setData(res);
      })
      .catch(() => {})
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [filter, granularity, groupBy, refreshTick]);

  const chartOption = useMemo<echarts.EChartsOption>(() => {
    if (!data || data.series.length === 0) return {};
    const verifiableSeries = data.series.filter(
      (s) => s.semantics === 'includes_cache' || s.semantics === 'excludes_cache'
    );
    const buckets = Array.from(new Set(verifiableSeries.map((s) => s.bucket))).sort();
    if (buckets.length === 0) return {};

    const sumBy = (bucket: string, field: 'cacheRead' | 'uncached' | 'output') => {
      const pts = verifiableSeries.filter((s) => s.bucket === bucket);
      return pts.reduce<number>((acc, p) => acc + (p[field] ?? 0), 0);
    };

    return {
      tooltip: { trigger: 'axis', axisPointer: { type: 'shadow' } },
      legend: { bottom: 0 },
      grid: { left: 60, right: 20, top: 20, bottom: 42 },
      xAxis: { type: 'category', data: buckets, axisLabel: { color: '#64748b', fontSize: 11 } },
      yAxis: { type: 'value', splitLine: { lineStyle: { color: '#eef2f7' } } },
      series: [
        {
          name: '缓存读取',
          type: 'bar',
          stack: 'input',
          itemStyle: { color: '#3b82f6' },
          data: buckets.map((b) => sumBy(b, 'cacheRead'))
        },
        {
          name: '未缓存输入',
          type: 'bar',
          stack: 'input',
          itemStyle: { color: '#93c5fd' },
          data: buckets.map((b) => sumBy(b, 'uncached'))
        },
        {
          name: '输出',
          type: 'bar',
          itemStyle: { color: '#10b981' },
          data: buckets.map((b) => sumBy(b, 'output'))
        }
      ]
    };
  }, [data]);

  return (
    <div className="stack">
      <FilterBar
        filter={filter}
        onChange={onFilterChange}
        projects={projects}
        models={models}
        onExport={onExport}
      />

      <div className="card" style={{ padding: '12px 16px', display: 'flex', alignItems: 'center', gap: 16, flexWrap: 'wrap' }}>
        <label className="filter-group">
          <span>聚合周期</span>
          <select className="select" value={granularity} onChange={(e) => setGranularity(e.target.value as 'day' | 'week' | 'month')}>
            <option value="day">按日聚合</option>
            <option value="week">按周聚合</option>
            <option value="month">按月聚合</option>
          </select>
        </label>
        <label className="filter-group">
          <span>下钻维度</span>
          <select className="select" value={groupBy} onChange={(e) => setGroupBy(e.target.value as 'agent' | 'project' | 'model')}>
            <option value="agent">按客户端 Agent</option>
            <option value="project">按项目</option>
            <option value="model">按模型</option>
          </select>
        </label>
        <span style={{ fontSize: 12, color: 'var(--text-muted)', marginLeft: 'auto' }}>
          严格规则：相同输入语义方可合计；缺失字段显示「—」而非 0
        </span>
      </div>

      {data && data.warnings.length > 0 && (
        <div className="notice notice-warn">
          <div>
            <strong>口径保护说明：</strong>
            <ul style={{ margin: '4px 0 0 18px', padding: 0 }}>
              {data.warnings.map((w, i) => (
                <li key={i}>{w}</li>
              ))}
            </ul>
          </div>
        </div>
      )}

      {loading && !data && <div className="empty-state">加载用量分析中...</div>}

      {data && (
        <>
          {/* Verifiable chart */}
          <div className="card">
            <div className="card-header">
              <div>
                <h3 className="card-title">可核对用量分项趋势（仅同口径记录）</h3>
                <div className="card-subtitle">已排除未知语义与未证实合并规则的记录</div>
              </div>
            </div>
            {Object.keys(chartOption).length > 0 ? (
              <EChartBox option={chartOption} height={260} />
            ) : (
              <div className="empty-state">当前筛选暂无可验证同口径（includes_cache / excludes_cache）趋势记录</div>
            )}
          </div>

          {/* Breakdown Table */}
          <div className="card">
            <div className="card-header">
              <div>
                <h3 className="card-title">分口径用量明细表</h3>
                <div className="card-subtitle">输入、输出、推理、缓存读/写、未缓存独立分列展示</div>
              </div>
            </div>
            {data.rows.length === 0 ? (
              <div className="empty-state">暂无可展示的用量事实记录</div>
            ) : (
              <div className="table-wrap">
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>分组</th>
                      <th>客户端</th>
                      <th>语义口径</th>
                      <th className="right">已确认请求</th>
                      <th className="right">总输入</th>
                      <th className="right">缓存读</th>
                      <th className="right">缓存写</th>
                      <th className="right">未缓存</th>
                      <th className="right">输出</th>
                      <th className="right">推理子项</th>
                      <th className="right">命中率</th>
                      <th className="right">最近请求输入(近似上下文)</th>
                    </tr>
                  </thead>
                  <tbody>
                    {data.rows.map((r, idx) => (
                      <tr key={idx}>
                        <td style={{ fontWeight: 600 }}>{r.groupKey}</td>
                        <td>
                          <AgentBadge agent={r.agent} />
                        </td>
                        <td>
                          <span className="badge badge-muted">{r.semantics}</span>
                          {r.separateFieldsNote && (
                            <div style={{ fontSize: 11, color: 'var(--text-muted)', marginTop: 2 }}>
                              {r.separateFieldsNote}
                            </div>
                          )}
                        </td>
                        <td className="right num">{formatNumber(r.confirmedRequests)}</td>
                        <td className="right num" title={r.totalInput.reason}>
                          {formatMetric(r.totalInput)}
                        </td>
                        <td className="right num" title={r.cacheRead.reason}>
                          {formatMetric(r.cacheRead)}
                        </td>
                        <td className="right num" title={r.cacheWrite.reason}>
                          {formatMetric(r.cacheWrite)}
                        </td>
                        <td className="right num" title={r.uncached.reason}>
                          {formatMetric(r.uncached)}
                        </td>
                        <td className="right num" title={r.output.reason}>
                          {formatMetric(r.output)}
                        </td>
                        <td className="right num" title={r.reasoning.reason}>
                          {formatMetric(r.reasoning)}
                        </td>
                        <td className="right num" title={r.cacheHitRate.reason}>
                          {formatPercent(r.cacheHitRate.value, r.cacheHitRate.quality)}
                        </td>
                        <td className="right num" title={r.latestContextInput.reason}>
                          {formatMetric(r.latestContextInput)}
                          {r.contextCapacity.value !== null && ` / ${formatNumber(r.contextCapacity.value)}`}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </div>

          {/* Cursor CLI result 4-field independent panel */}
          {data.cursorCliSeparateRecords.length > 0 && (
            <div className="card">
              <div className="card-header">
                <div>
                  <h3 className="card-title">Cursor CLI Result 原生四字段独立视图</h3>
                  <div className="card-subtitle">
                    分别展示 usage.inputTokens / outputTokens / cacheReadTokens / cacheWriteTokens，绝不盲加
                  </div>
                </div>
                <QualityBadge quality="reported" />
              </div>
              <div className="table-wrap">
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>时间</th>
                      <th>模型</th>
                      <th className="right">inputTokens</th>
                      <th className="right">outputTokens</th>
                      <th className="right">cacheReadTokens</th>
                      <th className="right">cacheWriteTokens</th>
                      <th className="right">证据</th>
                    </tr>
                  </thead>
                  <tbody>
                    {data.cursorCliSeparateRecords.map((rec) => (
                      <tr key={rec.eventId}>
                        <td className="num">{rec.occurredAtUtc ? formatLocalTime(rec.occurredAtUtc) : '未定日期'}</td>
                        <td>{rec.model || '—'}</td>
                        <td className="right num">{formatNumber(rec.inputTokens)}</td>
                        <td className="right num">{formatNumber(rec.outputTokens)}</td>
                        <td className="right num">{formatNumber(rec.cacheReadTokens)}</td>
                        <td className="right num">{formatNumber(rec.cacheWriteTokens)}</td>
                        <td className="right">
                          <button className="btn btn-sm" onClick={() => onJumpEvidence(rec.eventId)}>
                            查看证据
                          </button>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </div>
          )}

          {/* Antigravity raw step table */}
          {data.antigravityRawSteps.length > 0 && (
            <div className="card">
              <div className="card-header">
                <div>
                  <h3 className="card-title">Antigravity 源端原始步骤计量视图（禁套 Codex 公式）</h3>
                  <div className="card-subtitle">
                    保留 PLANNER_RESPONSE 与 CHECKPOINT 原值；CHECKPOINT 仅核对不累加，未缓存/总输入/命中率保持未知
                  </div>
                </div>
                <QualityBadge quality="unknown" title="缓存包含关系未证实" />
              </div>
              <div className="table-wrap">
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>步骤</th>
                      <th>事件类型</th>
                      <th>模型</th>
                      <th className="right">input_tokens</th>
                      <th className="right">cache_read_tokens</th>
                      <th className="right">output_tokens</th>
                      <th>未缓存 / 命中率</th>
                      <th>说明</th>
                      <th className="right">证据</th>
                    </tr>
                  </thead>
                  <tbody>
                    {data.antigravityRawSteps.map((st) => (
                      <tr key={st.eventId}>
                        <td className="num">{st.stepIndex !== null ? `#${st.stepIndex}` : '—'}</td>
                        <td>
                          <span className={`badge ${st.kind === 'checkpoint' ? 'badge-warn' : 'badge-info'}`}>
                            {st.kind}
                          </span>
                        </td>
                        <td>{st.model || '—'}</td>
                        <td className="right num">{formatNumber(st.inputRaw)}</td>
                        <td className="right num">{formatNumber(st.cacheReadRaw)}</td>
                        <td className="right num">{formatNumber(st.outputRaw)}</td>
                        <td style={{ color: 'var(--text-muted)' }}>—（未知）</td>
                        <td style={{ fontSize: 11.5, color: 'var(--text-secondary)' }}>{st.note}</td>
                        <td className="right">
                          <button className="btn btn-sm" onClick={() => onJumpEvidence(st.eventId)}>
                            查看证据
                          </button>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </div>
          )}
        </>
      )}
    </div>
  );
};
