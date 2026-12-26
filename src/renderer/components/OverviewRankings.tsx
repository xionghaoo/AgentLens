import React from 'react';
import { formatExactInteger } from '../../shared/format';
import type { OverviewDashboardRank, QueryFilter } from '../../shared/types';
import { buildRankingRows, type RankingDimension } from '../overview/dashboardModel';
import { TokenAmount } from './TokenAmount';

interface OverviewRankingsProps {
  dimension: RankingDimension;
  rankings: {
    agent: OverviewDashboardRank[];
    model: OverviewDashboardRank[];
    project: OverviewDashboardRank[];
  };
  filter: QueryFilter;
  onDimensionChange: (dimension: RankingDimension) => void;
  onSelectRank: (dimension: RankingDimension, key: string) => void;
}

const DIMENSION_TABS: Array<{ id: RankingDimension; label: string }> = [
  { id: 'agent', label: '客户端' },
  { id: 'model', label: '模型' },
  { id: 'project', label: '项目' }
];

function formatShare(share: number | null): string {
  if (share === null) {
    return '—';
  }
  return `${(share * 100).toFixed(1)}%`;
}

export const OverviewRankings: React.FC<OverviewRankingsProps> = ({
  dimension,
  rankings,
  filter,
  onDimensionChange,
  onSelectRank
}) => {
  const rows = buildRankingRows(dimension, rankings[dimension], filter);
  return (
    <div className="card overview-rank-card">
      <div className="card-header">
        <div>
          <h3 className="card-title">用量排行</h3>
          <div className="card-subtitle">当前筛选范围，点击可联动筛选</div>
        </div>
        <div className="overview-seg" role="tablist" aria-label="排行维度">
          {DIMENSION_TABS.map((tab) => (
            <button
              key={tab.id}
              type="button"
              className={`overview-seg-btn ${dimension === tab.id ? 'active' : ''}`}
              onClick={() => onDimensionChange(tab.id)}
            >
              {tab.label}
            </button>
          ))}
        </div>
      </div>
      {rows.length === 0 ? (
        <div className="empty-state">当前筛选暂无排行</div>
      ) : (
        <ol className="overview-rank-list">
          {rows.map((row, index) => (
            <li key={`${dimension}-${row.key || 'unlabeled'}-${index}`}>
              <button
                type="button"
                className={`overview-rank-row ${row.isSelected ? 'selected' : ''}`}
                disabled={!row.canFilter}
                onClick={() => onSelectRank(dimension, row.key)}
                title={row.canFilter ? `筛选 ${row.label}` : '缺失分组不可筛选'}
              >
                <span className="overview-rank-index num">{index + 1}</span>
                <span className="overview-rank-main">
                  <span className="overview-rank-label">{row.label}</span>
                  <span className="overview-rank-bar" aria-hidden="true">
                    <span style={{ width: `${Math.max(0, Math.min(100, (row.share ?? 0) * 100))}%` }} />
                  </span>
                </span>
                <span className="overview-rank-metrics">
                  <TokenAmount value={row.total} />
                  <span className="overview-rank-share num">{formatShare(row.share)}</span>
                  <span className="overview-rank-count num">{formatExactInteger(row.recordCount)} 条</span>
                </span>
              </button>
            </li>
          ))}
        </ol>
      )}
    </div>
  );
};
