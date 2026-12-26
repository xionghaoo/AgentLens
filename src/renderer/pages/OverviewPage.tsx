import React, { useMemo } from 'react';
import type * as echarts from 'echarts';
import { AGENT_DISPLAY_NAMES } from '../../shared/constants';
import {
  formatDurationMs,
  formatLocalTime,
  formatMetric,
  formatNumber,
  formatPercent,
  getLocalTimezone
} from '../../shared/format';
import { localDayClickToUtcRange, rememberQuickDatePreset } from '../../shared/localDay';
import type { OverviewResponse, QueryFilter } from '../../shared/types';
import { AgentBadge, SourceStateBadge } from '../components/Badge';
import { EChartBox } from '../components/EChartBox';
import { FilterBar } from '../components/FilterBar';
import { KpiCard } from '../components/KpiCard';
import { OnboardingCard } from '../components/OnboardingCard';
import { OverviewDashboard } from '../components/OverviewDashboard';
import { isOverviewDashboard } from '../overview/dashboardModel';
import '../overviewDashboard.css';

interface OverviewPageProps {
  data: OverviewResponse | null;
  loading: boolean;
  filter: QueryFilter;
  onFilterChange: (next: QueryFilter) => void;
  onNavigateSessions: (patch?: Partial<QueryFilter>, sessionId?: string) => void;
  onNavigateUsage: () => void;
  onNavigateSources: () => void;
  onExport: (format: 'csv' | 'json') => void;
  onRefresh: () => void;
}

export const OverviewPage: React.FC<OverviewPageProps> = ({
  data,
  loading,
  filter,
  onFilterChange,
  onNavigateSessions,
  onNavigateUsage,
  onNavigateSources,
  onExport,
  onRefresh
}) => {
  const trendOption = useMemo<echarts.EChartsOption>(() => {
    if (!data || !Array.isArray(data.trends) || data.trends.length === 0) return {};
    const buckets = Array.from(new Set(data.trends.map((t) => t.bucket))).sort();
    const agents: Array<'codex' | 'cursor' | 'antigravity'> = ['codex', 'cursor', 'antigravity'];
    const colors: Record<string, string> = {
      codex: '#2563eb',
      cursor: '#10b981',
      antigravity: '#f59e0b'
    };

    const hasAnyVerifiableInput = data.trends.some((t) => t.totalInput !== null);

    const series = agents
      .filter((ag) => data.trends.some((t) => t.agent === ag))
      .map((ag) => ({
        name: `${AGENT_DISPLAY_NAMES[ag]}${hasAnyVerifiableInput ? '' : ' (事件数)'}`,
        type: 'bar' as const,
        barMaxWidth: 28,
        itemStyle: { color: colors[ag], borderRadius: [4, 4, 0, 0] },
        data: buckets.map((b) => {
          const pts = data.trends.filter((t) => t.bucket === b && t.agent === ag);
          if (pts.length === 0) return null;
          if (hasAnyVerifiableInput) {
            const sum = pts.reduce<number | null>((acc, p) => (p.totalInput !== null ? (acc ?? 0) + p.totalInput : acc), null);
            return sum;
          }
          return pts.reduce((acc, p) => acc + p.eventsCount, 0);
        })
      }));

    return {
      tooltip: { trigger: 'axis', axisPointer: { type: 'shadow' } },
      legend: { bottom: 0, textStyle: { color: '#475569', fontSize: 12 } },
      grid: { left: 56, right: 20, top: 20, bottom: 42 },
      xAxis: {
        type: 'category',
        data: buckets,
        axisLabel: { color: '#64748b', fontSize: 11 }
      },
      yAxis: {
        type: 'value',
        name: hasAnyVerifiableInput ? '可核对输入 Token' : '事件数',
        nameTextStyle: { color: '#64748b', fontSize: 11 },
        splitLine: { lineStyle: { color: '#eef2f7' } },
        axisLabel: { color: '#64748b', fontSize: 11 }
      },
      series
    };
  }, [data]);

  if (loading && !data) {
    return <div className="empty-state">正在加载本地观测总览...</div>;
  }

  if (!data) {
    return <div className="empty-state">正在加载本地观测总览...</div>;
  }

  if (
    !Array.isArray(data.trends) ||
    !Array.isArray(data.bySource) ||
    !Array.isArray(data.recentSessions) ||
    !Array.isArray(data.coverageNotices) ||
    !Array.isArray(data.availableProjects) ||
    !Array.isArray(data.availableModels) ||
    !data.filterSummary ||
    !data.confirmedRequests ||
    !data.verifiableInputSummary ||
    !Array.isArray(data.verifiableInputSummary.excludedAgents) ||
    !data.verifiableOutputSummary ||
    !data.cacheHitSummary
  ) {
    throw new Error('OVERVIEW_CONTRACT');
  }

  if (data.dashboard !== undefined && !isOverviewDashboard(data.dashboard)) {
    throw new Error('OVERVIEW_CONTRACT');
  }

  if (data.totalSourceCount === 0) {
    return <OnboardingCard onSourceAdded={onRefresh} />;
  }

  const timezone = filter.timezone || data.timezone || getLocalTimezone();
  const hasDashboard = Boolean(data.dashboard);

  const legacyKpis = (
    <>
      <div className="kpi-grid">
        <KpiCard
          label="活跃来源 / 会话数"
          valueText={`${data.activeSourceCount} / ${formatNumber(data.totalSessions)}`}
          subtext={`已登记 ${data.totalSourceCount} 个授权数据源 · 点击查看会话列表`}
          onClick={() => onNavigateSessions()}
        />
        <KpiCard
          label="已确认模型请求"
          valueText={formatMetric(data.confirmedRequests)}
          isUnknown={data.confirmedRequests.value === null}
          quality={data.confirmedRequests.quality}
          subtext={data.confirmedRequests.reason || '仅计已确认且去重的模型请求'}
          onClick={() => onNavigateUsage()}
        />
        <KpiCard
          label={data.verifiableInputSummary.label}
          valueText={formatNumber(data.verifiableInputSummary.value, data.verifiableInputSummary.quality)}
          isUnknown={data.verifiableInputSummary.value === null}
          quality={data.verifiableInputSummary.quality}
          subtext={
            data.verifiableInputSummary.excludedAgents.length > 0
              ? `未纳入：${data.verifiableInputSummary.excludedAgents.map((e) => AGENT_DISPLAY_NAMES[e.agent]).join('、')}`
              : '仅合计相同语义且可验证的输入记录'
          }
          onClick={() => onNavigateUsage()}
        />
        <KpiCard
          label="缓存命中率（同口径）"
          valueText={formatPercent(data.cacheHitSummary.rate, data.cacheHitSummary.quality)}
          isUnknown={data.cacheHitSummary.rate === null}
          quality={data.cacheHitSummary.quality}
          subtext={`参与样本 ${data.cacheHitSummary.sampleCount} 条 · ${data.cacheHitSummary.excludedNote}`}
          onClick={() => onNavigateUsage()}
        />
      </div>

      <div className="kpi-grid" style={{ gridTemplateColumns: 'repeat(3, minmax(0, 1fr))' }}>
        <KpiCard
          label={data.verifiableOutputSummary.label}
          valueText={formatNumber(data.verifiableOutputSummary.value, data.verifiableOutputSummary.quality)}
          isUnknown={data.verifiableOutputSummary.value === null}
          quality={data.verifiableOutputSummary.quality}
          subtext="仅统计具备已报告输出字段的记录"
          onClick={() => onNavigateUsage()}
        />
        <KpiCard
          label="明确工具失败"
          valueText={formatNumber(data.toolFailureCount)}
          subtext="不含取消、未观察到结束或未知状态调用"
          onClick={() => onNavigateSessions()}
        />
        <KpiCard
          label="平均采集延迟"
          valueText={formatDurationMs(data.avgIngestDelayMs)}
          isUnknown={data.avgIngestDelayMs === null}
          subtext={`视图更新时间 ${formatLocalTime(data.generatedAtUtc, data.timezone)}`}
        />
      </div>
    </>
  );

  const sourceTable = (
    <div className="card">
      <div className="card-header">
        <div>
          <h3 className="card-title">分来源覆盖与计量口径</h3>
          <div className="card-subtitle">跨 Agent 默认分来源展示，不同语义或缺失用量不强行混加</div>
        </div>
        <button className="btn btn-sm" onClick={onNavigateSources}>
          管理数据源
        </button>
      </div>
      <div className="table-wrap">
        <table className="data-table">
          <thead>
            <tr>
              <th>来源</th>
              <th>状态</th>
              <th className="right">会话</th>
              <th className="right">已确认请求</th>
              <th className="right">可核对总输入</th>
              <th className="right">缓存读取</th>
              <th className="right">未缓存输入</th>
              <th className="right">输出</th>
              <th className="right">命中率</th>
              <th>覆盖说明</th>
            </tr>
          </thead>
          <tbody>
            {data.bySource.map((s) => (
              <tr
                key={s.sourceId}
                style={{ cursor: 'pointer' }}
                onClick={() => onNavigateSessions({ sourceId: s.sourceId, agent: s.agent })}
              >
                <td>
                  <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                    <AgentBadge agent={s.agent} />
                    <span style={{ fontWeight: 600 }}>{s.rootAlias}</span>
                  </div>
                </td>
                <td>
                  <SourceStateBadge state={s.state} />
                </td>
                <td className="right num">{formatNumber(s.sessionCount)}</td>
                <td className="right num">{formatNumber(s.confirmedRequests)}</td>
                <td className="right num" title={s.totalInput.reason}>
                  {formatMetric(s.totalInput)}
                </td>
                <td className="right num" title={s.cacheRead.reason}>
                  {formatMetric(s.cacheRead)}
                </td>
                <td className="right num" title={s.uncachedInput.reason}>
                  {formatMetric(s.uncachedInput)}
                </td>
                <td className="right num" title={s.output.reason}>
                  {formatMetric(s.output)}
                </td>
                <td className="right num" title={s.cacheHitRate.reason}>
                  {formatPercent(s.cacheHitRate.value, s.cacheHitRate.quality)}
                </td>
                <td style={{ fontSize: 12, color: 'var(--text-secondary)' }}>{s.coverageNote}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );

  const trendCard = (
    <div className="card">
      <div className="card-header">
        <div>
          <h3 className="card-title">分来源按日趋势</h3>
          <div className="card-subtitle">点击柱状日期联动筛选对应日期的会话明细</div>
        </div>
      </div>
      {data.trends.length > 0 ? (
        <EChartBox
          option={trendOption}
          height={260}
          onPointClick={(params) => {
            if (params.name && /^\d{4}-\d{2}-\d{2}$/.test(params.name)) {
              rememberQuickDatePreset(null);
              const range = localDayClickToUtcRange(params.name, timezone);
              onNavigateSessions({
                startUtc: range.startUtc,
                endUtc: range.endUtc,
                timezone: range.timezone
              });
            }
          }}
        />
      ) : (
        <div className="empty-state">当前筛选区间暂无趋势数据</div>
      )}
    </div>
  );

  const recentSessionsCard = (
    <div className="card">
      <div className="card-header">
        <div>
          <h3 className="card-title">最近活动会话</h3>
          <div className="card-subtitle">无时间戳记录仅按文件活动顺序呈现，不虚构耗时</div>
        </div>
        <button className="btn btn-sm" onClick={() => onNavigateSessions()}>
          查看全部
        </button>
      </div>
      {data.recentSessions.length === 0 ? (
        <div className="empty-state">暂无匹配会话</div>
      ) : (
        <div className="table-wrap">
          <table className="data-table">
            <thead>
              <tr>
                <th>客户端 / 会话</th>
                <th>项目</th>
                <th className="right">可核对输入</th>
                <th>工具</th>
                <th>活动时间</th>
              </tr>
            </thead>
            <tbody>
              {data.recentSessions.map((ses) => (
                <tr
                  key={ses.id}
                  style={{ cursor: 'pointer' }}
                  onClick={() => onNavigateSessions(undefined, ses.id)}
                >
                  <td>
                    <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                      <AgentBadge agent={ses.agent} />
                      <span className="mono">{typeof ses.externalId === 'string' ? ses.externalId.slice(0, 18) : '—'}</span>
                    </div>
                  </td>
                  <td style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
                    {ses.projectKey || '—'}
                  </td>
                  <td className="right num">
                    {ses.knownTotalInput !== null ? formatNumber(ses.knownTotalInput) : '—'}
                  </td>
                  <td className="right num">
                    {ses.toolCallCount}
                    {ses.toolFailureCount > 0 && (
                      <span style={{ color: 'var(--err-text)', marginLeft: 4 }}>
                        ({ses.toolFailureCount}失败)
                      </span>
                    )}
                  </td>
                  <td className="num" style={{ fontSize: 12 }}>
                    {ses.endUtc ? formatLocalTime(ses.endUtc, data.timezone) : '未定日期'}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );

  return (
    <div className="stack overview-page">
      <FilterBar
        filter={filter}
        onChange={onFilterChange}
        projects={data.availableProjects}
        models={data.availableModels}
        onExport={onExport}
        exportCsvLabel="导出会话脱敏 CSV"
        exportJsonLabel="导出会话脱敏 JSON"
      />

      {data.coverageNotices.length > 0 && (
        <details className="notice notice-warn overview-coverage-notice">
          <summary>
            <strong>来源覆盖提示</strong>
            <span className="overview-coverage-notice-count">{data.coverageNotices.length} 条限制</span>
            <button
              className="btn btn-sm"
              onClick={(event) => {
                event.preventDefault();
                event.stopPropagation();
                onNavigateSources();
              }}
            >
              数据源与诊断
            </button>
          </summary>
          <div className="overview-coverage-notice-body">
            {data.coverageNotices.join(' ')}
          </div>
        </details>
      )}

      {data.dashboard ? (
        <OverviewDashboard
          dashboard={data.dashboard}
          filter={filter}
          timezone={timezone}
          scanRangeNote={data.filterSummary.scanRangeNote}
          statRangeNote={data.filterSummary.statRangeNote}
          onFilterChange={onFilterChange}
        />
      ) : (
        <div className="notice notice-info">固定周期与排行将在总览返回 dashboard 后显示。</div>
      )}

      {hasDashboard ? (
        <>
          {sourceTable}
          {recentSessionsCard}
          <details className="overview-legacy-fold">
            <summary>旧版指标与趋势</summary>
            {legacyKpis}
            {trendCard}
          </details>
        </>
      ) : (
        <>
          <div className="overview-legacy-title">覆盖与明细</div>
          {legacyKpis}
          {sourceTable}
          <div className="grid-2">
            {trendCard}
            {recentSessionsCard}
          </div>
        </>
      )}
    </div>
  );
};
