import React, { useMemo } from 'react';
import type * as echarts from 'echarts';
import { formatExactInteger } from '../../shared/format';
import { formatFullTokenAmount, formatTokenAmount } from '../../shared/formatTokenAmount';
import type { OverviewDashboardDay } from '../../shared/types';
import {
  RECENT_CHART_DAY_OPTIONS,
  type RecentChartDayCount
} from '../overview/dashboardModel';
import { EChartBox } from './EChartBox';

interface OverviewDailyChartProps {
  dayCount: RecentChartDayCount;
  rows: Array<{ date: string; day: OverviewDashboardDay | null }>;
  onDayCountChange: (dayCount: RecentChartDayCount) => void;
  onSelectDay: (date: string) => void;
}

function tooltipLine(label: string, value: number | null): string {
  return `${label} ${formatFullTokenAmount(value)}`;
}

export const OverviewDailyChart: React.FC<OverviewDailyChartProps> = ({
  dayCount,
  rows,
  onDayCountChange,
  onSelectDay
}) => {
  const option = useMemo<echarts.EChartsOption>(() => {
    const dates = rows.map((row) => row.date);
    return {
      tooltip: {
        trigger: 'axis',
        axisPointer: { type: 'shadow' },
        formatter: (params) => {
          const items = Array.isArray(params) ? params : [params];
          const first = items[0] as { axisValue?: string; dataIndex?: number } | undefined;
          const date = typeof first?.axisValue === 'string' ? first.axisValue : '';
          const row = rows.find((item) => item.date === date) ?? rows[first?.dataIndex ?? -1];
          if (!row?.day) {
            return `${date}<br/>无数据`;
          }
          return [
            date,
            tooltipLine('输入', row.day.input),
            tooltipLine('输出', row.day.output),
            tooltipLine('合计', row.day.total),
            tooltipLine('缓存读取', row.day.cacheRead),
            `记录 ${formatExactInteger(row.day.recordCount)}`
          ].join('<br/>');
        }
      },
      legend: { bottom: 0, textStyle: { color: '#475569', fontSize: 12 } },
      grid: { left: 64, right: 16, top: 18, bottom: 42 },
      xAxis: {
        type: 'category',
        data: dates,
        axisLabel: { color: '#64748b', fontSize: 11 }
      },
      yAxis: {
        type: 'value',
        splitLine: { lineStyle: { color: '#eef2f7' } },
        axisLabel: {
          color: '#64748b',
          fontSize: 11,
          formatter: (value: number) => formatTokenAmount(value)
        }
      },
      series: [
        {
          name: '输入',
          type: 'bar',
          stack: 'daily',
          barMaxWidth: 22,
          itemStyle: { color: '#2563eb', borderRadius: [0, 0, 0, 0] },
          data: rows.map((row) => (row.day ? row.day.input : null))
        },
        {
          name: '输出',
          type: 'bar',
          stack: 'daily',
          barMaxWidth: 22,
          itemStyle: { color: '#10b981', borderRadius: [4, 4, 0, 0] },
          data: rows.map((row) => (row.day ? row.day.output : null))
        }
      ]
    };
  }, [rows]);

  return (
    <div className="card overview-chart-card">
      <div className="card-header">
        <div>
          <h3 className="card-title">每日用量</h3>
          <div className="card-subtitle">输入与输出分列堆叠，点击日期进入单日筛选</div>
        </div>
        <div className="overview-seg" role="tablist" aria-label="最近天数">
          {RECENT_CHART_DAY_OPTIONS.map((optionCount) => (
            <button
              key={optionCount}
              type="button"
              className={`overview-seg-btn ${dayCount === optionCount ? 'active' : ''}`}
              onClick={() => onDayCountChange(optionCount)}
            >
              最近 {optionCount} 天
            </button>
          ))}
        </div>
      </div>
      {rows.some((row) => row.day) ? (
        <EChartBox
          option={option}
          height={248}
          onPointClick={(params) => {
            if (params.name && /^\d{4}-\d{2}-\d{2}$/.test(params.name)) {
              onSelectDay(params.name);
            }
          }}
        />
      ) : (
        <div className="empty-state">最近区间暂无按日数据</div>
      )}
    </div>
  );
};
