import React, { useMemo, useState } from 'react';
import { formatExactInteger } from '../../shared/format';
import { localDayClickToUtcRange, rememberQuickDatePreset, utcRangeToLocalDayInputs } from '../../shared/localDay';
import type { OverviewDashboard as OverviewDashboardData, QueryFilter } from '../../shared/types';
import {
  applyRankingFilter,
  buildFixedPeriodSummary,
  buildRecentChartDays,
  buildYearHeatmapGrid,
  coverageDaySpan,
  formatChangeRatio,
  formatExcludedAgentLabel,
  indexDashboardDays,
  summarizeCurrentRange,
  type RankingDimension,
  type RecentChartDayCount
} from '../overview/dashboardModel';
import { OverviewDailyChart } from './OverviewDailyChart';
import { OverviewRankings } from './OverviewRankings';
import { OverviewYearHeatmap } from './OverviewYearHeatmap';
import { TokenAmount } from './TokenAmount';

interface OverviewDashboardProps {
  dashboard: OverviewDashboardData;
  filter: QueryFilter;
  timezone: string;
  scanRangeNote: string;
  statRangeNote: string;
  onFilterChange: (next: QueryFilter) => void;
}

function PeriodCard({
  label,
  dateLabel,
  total,
  input,
  output,
  extra
}: {
  label: string;
  dateLabel: string;
  total: number | null;
  input: number | null;
  output: number | null;
  extra?: React.ReactNode;
}) {
  return (
    <div className={`overview-period-card ${total === null ? 'unknown' : ''}`}>
      <div className="overview-period-label">{label}</div>
      <div className="overview-period-value num">
        <TokenAmount value={total} />
      </div>
      <div className="overview-period-meta">
        输入 <TokenAmount value={input} /> · 输出 <TokenAmount value={output} />
      </div>
      <div className="overview-period-date">{dateLabel}</div>
      {extra}
    </div>
  );
}

export const OverviewDashboard: React.FC<OverviewDashboardProps> = ({
  dashboard,
  filter,
  timezone,
  scanRangeNote,
  statRangeNote,
  onFilterChange
}) => {
  const [chartDays, setChartDays] = useState<RecentChartDayCount>(7);
  const [rankingDimension, setRankingDimension] = useState<RankingDimension>('agent');
  const indexedDays = useMemo(() => indexDashboardDays(dashboard.days), [dashboard.days]);
  const periods = useMemo(
    () => buildFixedPeriodSummary(dashboard.today, indexedDays),
    [dashboard.today, indexedDays]
  );
  const currentRange = useMemo(
    () => summarizeCurrentRange(dashboard, filter, timezone),
    [dashboard, filter, timezone]
  );
  const chartRows = useMemo(
    () => buildRecentChartDays(dashboard.today, chartDays, indexedDays),
    [dashboard.today, chartDays, indexedDays]
  );
  const heatmap = useMemo(
    () => buildYearHeatmapGrid(dashboard.today, indexedDays),
    [dashboard.today, indexedDays]
  );
  const selectedDayInputs = utcRangeToLocalDayInputs(filter.startUtc, filter.endUtc, timezone);
  const selectedDay =
    selectedDayInputs.startDay && selectedDayInputs.startDay === selectedDayInputs.endDay
      ? selectedDayInputs.startDay
      : '';

  const applyDayFilter = (date: string) => {
    rememberQuickDatePreset(null);
    const range = localDayClickToUtcRange(date, timezone);
    onFilterChange({
      ...filter,
      startUtc: range.startUtc,
      endUtc: range.endUtc,
      timezone: range.timezone,
      undatedOnly: false
    });
  };

  const excludedText =
    dashboard.excludedAgents.length > 0
      ? dashboard.excludedAgents.map(formatExcludedAgentLabel).join('、')
      : '无';

  return (
    <div className="overview-dashboard">
      <section className="overview-section">
        <div className="overview-section-head">
          <h2>固定周期</h2>
          <span>按统计时区自然日，不受当前日期筛选影响</span>
        </div>
        <div className="overview-period-grid">
          <PeriodCard
            label="今日"
            dateLabel={periods.today.dateLabel}
            total={periods.today.totals.total}
            input={periods.today.totals.input}
            output={periods.today.totals.output}
            extra={
              <div className={`overview-period-change ${
                periods.todayChangeDelta === null
                  ? ''
                  : periods.todayChangeDelta > 0
                    ? 'up'
                    : periods.todayChangeDelta < 0
                      ? 'down'
                      : ''
              }`}>
                {formatChangeRatio(periods.todayChangeRatio, periods.todayChangeDelta)}
              </div>
            }
          />
          <PeriodCard
            label="昨日"
            dateLabel={periods.yesterday.dateLabel}
            total={periods.yesterday.totals.total}
            input={periods.yesterday.totals.input}
            output={periods.yesterday.totals.output}
          />
          <PeriodCard
            label="本周累计"
            dateLabel={periods.week.dateLabel}
            total={periods.week.totals.total}
            input={periods.week.totals.input}
            output={periods.week.totals.output}
          />
          <PeriodCard
            label="本月累计"
            dateLabel={periods.month.dateLabel}
            total={periods.month.totals.total}
            input={periods.month.totals.input}
            output={periods.month.totals.output}
          />
        </div>
      </section>

      <section className="overview-section overview-range-section">
        <div className="overview-section-head overview-range-head">
          <div className="overview-range-title-row">
            <h2>当前筛选</h2>
            <div className={`overview-range-total ${currentRange.total === null ? 'unknown' : ''}`}>
              <span className="overview-range-total-label">总消耗</span>
              <span className="overview-range-total-value num">
                <TokenAmount value={currentRange.total} />
              </span>
            </div>
          </div>
          <span>跟随客户端、来源、模型、项目与日期</span>
        </div>
        <div className="overview-range-grid">
          <div className="overview-range-card">
            <div className="overview-period-label">输入</div>
            <div className="overview-range-value num">
              <TokenAmount value={currentRange.input} />
            </div>
          </div>
          <div className="overview-range-card">
            <div className="overview-period-label">输出</div>
            <div className="overview-range-value num">
              <TokenAmount value={currentRange.output} />
            </div>
          </div>
          <div className="overview-range-card">
            <div className="overview-period-label">缓存读取</div>
            <div className="overview-range-value num">
              <TokenAmount value={currentRange.cacheRead} />
            </div>
          </div>
          <div className="overview-range-card">
            <div className="overview-period-label">请求数</div>
            <div className="overview-range-value num">
              {currentRange.recordCount === null ? '—' : formatExactInteger(currentRange.recordCount)}
            </div>
          </div>
        </div>
        <div className="overview-coverage-compact">
          <span>覆盖 {coverageDaySpan(dashboard.days)}</span>
          <span>未纳入 {excludedText}</span>
          <details className="overview-coverage-details">
            <summary>口径说明</summary>
            <p>{scanRangeNote}</p>
            <p>{statRangeNote}</p>
          </details>
        </div>
      </section>

      <div className="overview-split">
        <OverviewDailyChart
          dayCount={chartDays}
          rows={chartRows}
          onDayCountChange={setChartDays}
          onSelectDay={applyDayFilter}
        />
        <OverviewRankings
          dimension={rankingDimension}
          rankings={dashboard.rankings}
          filter={filter}
          onDimensionChange={setRankingDimension}
          onSelectRank={(dimension, key) => onFilterChange(applyRankingFilter(filter, dimension, key))}
        />
      </div>

      <OverviewYearHeatmap
        grid={heatmap}
        selectedDate={selectedDay}
        onSelectDay={applyDayFilter}
      />
    </div>
  );
};
