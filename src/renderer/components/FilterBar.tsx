import React from 'react';
import type { AgentType, QueryFilter } from '../../shared/types';

interface FilterBarProps {
  filter: QueryFilter;
  onChange: (next: QueryFilter) => void;
  projects: string[];
  models: string[];
  showSearch?: boolean;
  onExport?: (format: 'csv' | 'json') => void;
}

export const FilterBar: React.FC<FilterBarProps> = ({
  filter,
  onChange,
  projects,
  models,
  showSearch = false,
  onExport
}) => {
  const update = (patch: Partial<QueryFilter>) => onChange({ ...filter, ...patch });

  return (
    <div className="filter-bar">
      <label className="filter-group">
        <span>客户端</span>
        <select
          className="select"
          value={filter.agent || 'all'}
          onChange={(e) => update({ agent: e.target.value as AgentType | 'all' })}
        >
          <option value="all">全部三端</option>
          <option value="codex">Codex</option>
          <option value="cursor">Cursor</option>
          <option value="antigravity">Antigravity</option>
        </select>
      </label>

      <label className="filter-group">
        <span>项目</span>
        <select
          className="select"
          value={filter.projectKey || 'all'}
          onChange={(e) => update({ projectKey: e.target.value })}
        >
          <option value="all">全部项目</option>
          {projects.map((p) => (
            <option key={p} value={p}>
              {p}
            </option>
          ))}
        </select>
      </label>

      <label className="filter-group">
        <span>模型</span>
        <select
          className="select"
          value={filter.model || 'all'}
          onChange={(e) => update({ model: e.target.value })}
        >
          <option value="all">全部模型</option>
          {models.map((m) => (
            <option key={m} value={m}>
              {m}
            </option>
          ))}
        </select>
      </label>

      <label className="filter-group">
        <span>起止日期</span>
        <input
          type="date"
          className="input"
          value={filter.startUtc ? filter.startUtc.slice(0, 10) : ''}
          onChange={(e) =>
            update({
              startUtc: e.target.value ? `${e.target.value}T00:00:00.000Z` : null,
              undatedOnly: false
            })
          }
        />
        <span>至</span>
        <input
          type="date"
          className="input"
          value={filter.endUtc ? filter.endUtc.slice(0, 10) : ''}
          onChange={(e) =>
            update({
              endUtc: e.target.value ? `${e.target.value}T23:59:59.999Z` : null,
              undatedOnly: false
            })
          }
        />
      </label>

      <label className="filter-group" style={{ cursor: 'pointer' }}>
        <input
          type="checkbox"
          checked={Boolean(filter.undatedOnly)}
          onChange={(e) =>
            update({
              undatedOnly: e.target.checked,
              startUtc: e.target.checked ? null : filter.startUtc,
              endUtc: e.target.checked ? null : filter.endUtc
            })
          }
        />
        <span>仅看未定日期</span>
      </label>

      {showSearch && (
        <input
          className="input"
          style={{ minWidth: 180 }}
          placeholder="搜索会话 ID / 项目 / 模型..."
          value={filter.search || ''}
          onChange={(e) => update({ search: e.target.value })}
        />
      )}

      <div style={{ marginLeft: 'auto', display: 'flex', gap: 6 }}>
        <button
          className="btn btn-sm"
          onClick={() =>
            onChange({
              agent: 'all',
              sourceId: 'all',
              projectKey: 'all',
              model: 'all',
              status: 'all',
              startUtc: null,
              endUtc: null,
              undatedOnly: false,
              search: ''
            })
          }
        >
          重置筛选
        </button>
        {onExport && (
          <>
            <button className="btn btn-sm" onClick={() => onExport('csv')}>
              导出脱敏 CSV
            </button>
            <button className="btn btn-sm" onClick={() => onExport('json')}>
              导出脱敏 JSON
            </button>
          </>
        )}
      </div>
    </div>
  );
};
