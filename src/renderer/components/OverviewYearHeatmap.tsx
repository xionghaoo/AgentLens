import React from 'react';
import { formatExactInteger } from '../../shared/format';
import { formatFullTokenAmount } from '../../shared/formatTokenAmount';
import {
  WEEKDAY_LABELS_MONDAY_FIRST,
  heatmapLevel,
  type YearHeatmapGrid
} from '../overview/dashboardModel';

interface OverviewYearHeatmapProps {
  grid: YearHeatmapGrid;
  selectedDate: string;
  onSelectDay: (date: string) => void;
}

function cellTitle(date: string, day: YearHeatmapGrid['weeks'][number]['days'][number]['day']): string {
  if (!day) {
    return `${date} 无数据`;
  }
  return [
    date,
    `输入 ${formatFullTokenAmount(day.input)}`,
    `输出 ${formatFullTokenAmount(day.output)}`,
    `合计 ${formatFullTokenAmount(day.total)}`,
    `缓存 ${formatFullTokenAmount(day.cacheRead)}`,
    `记录 ${formatExactInteger(day.recordCount)}`
  ].join(' · ');
}

export const OverviewYearHeatmap: React.FC<OverviewYearHeatmapProps> = ({
  grid,
  selectedDate,
  onSelectDay
}) => {
  return (
    <div className="card overview-heatmap-card">
      <div className="card-header">
        <div>
          <h3 className="card-title">近一年日历</h3>
          <div className="card-subtitle">
            {grid.startDate && grid.endDate ? `${grid.startDate} 至 ${grid.endDate}` : '暂无日期'}
            {' · '}
            点击进入单日筛选
          </div>
        </div>
        <div className="overview-heatmap-legend" aria-label="用量图例">
          <span className="overview-heatmap-swatch missing" />
          <span>无数据</span>
          <span className="overview-heatmap-swatch level-0" />
          <span>0</span>
          <span>少</span>
          <span className="overview-heatmap-swatch level-1" />
          <span className="overview-heatmap-swatch level-2" />
          <span className="overview-heatmap-swatch level-3" />
          <span className="overview-heatmap-swatch level-4" />
          <span>多</span>
        </div>
      </div>
      {grid.weeks.length === 0 ? (
        <div className="empty-state">暂无全年日历</div>
      ) : (
        <div className="overview-heatmap-scroll">
          <div className="overview-heatmap">
            <div className="overview-heatmap-months">
              <span className="overview-heatmap-weekday-spacer" />
              {grid.weeks.map((week, weekIndex) => (
                <span key={`month-${weekIndex}`} className="overview-heatmap-month">
                  {week.monthLabel ?? ''}
                </span>
              ))}
            </div>
            <div className="overview-heatmap-body">
              <div className="overview-heatmap-weekdays">
                {WEEKDAY_LABELS_MONDAY_FIRST.map((label, index) => (
                  <span key={label} className={index % 2 === 0 ? '' : 'muted'}>
                    {index % 2 === 0 ? label : ''}
                  </span>
                ))}
              </div>
              <div className="overview-heatmap-weeks">
                {grid.weeks.map((week, weekIndex) => (
                  <div key={`week-${weekIndex}`} className="overview-heatmap-week">
                    {week.days.map((cell, dayIndex) => {
                      if (!cell.inRange || !cell.date) {
                        return <span key={`pad-${weekIndex}-${dayIndex}`} className="overview-heatmap-cell pad" />;
                      }
                      const level = heatmapLevel(cell.day ? cell.day.total : null, grid.knownTotals);
                      const levelClass = level === null ? 'missing' : `level-${level}`;
                      const selectedClass = selectedDate === cell.date ? 'selected' : '';
                      return (
                        <button
                          key={cell.date}
                          type="button"
                          className={`overview-heatmap-cell ${levelClass} ${selectedClass}`}
                          title={cellTitle(cell.date, cell.day)}
                          aria-label={cellTitle(cell.date, cell.day)}
                          onClick={() => onSelectDay(cell.date as string)}
                        />
                      );
                    })}
                  </div>
                ))}
              </div>
            </div>
          </div>
        </div>
      )}
    </div>
  );
};
