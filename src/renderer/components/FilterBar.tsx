import React, { useMemo } from 'react';
import { getLocalTimezone } from '../../shared/format';
import {
  applyQuickDatePreset,
  localInclusiveDaysToUtcRange,
  matchQuickDatePreset,
  QUICK_DATE_PRESET_IDS,
  QUICK_DATE_PRESET_LABELS,
  rememberQuickDatePreset,
  utcRangeToLocalDayInputs,
  type QuickDatePresetId
} from '../../shared/localDay';
import type { AgentType, QueryFilter } from '../../shared/types';
import './filterBarQuickDates.css';

interface FilterBarProps {
  filter: QueryFilter;
  onChange: (next: QueryFilter) => void;
  projects: string[];
  models: string[];
  showSearch?: boolean;
  onExport?: (format: 'csv' | 'json') => void;
  exportCsvLabel?: string;
  exportJsonLabel?: string;
}

function resolveBarTimezone(filter: QueryFilter): string {
  return filter.timezone?.trim() || getLocalTimezone();
}

export const FilterBar: React.FC<FilterBarProps> = ({
  filter,
  onChange,
  projects,
  models,
  showSearch = false,
  onExport,
  exportCsvLabel = '导出会话脱敏 CSV',
  exportJsonLabel = '导出会话脱敏 JSON'
}) => {
  const timezone = resolveBarTimezone(filter);
  const dayInputs = utcRangeToLocalDayInputs(filter.startUtc, filter.endUtc, timezone);
  const selectedQuickDatePreset = useMemo(
    () => matchQuickDatePreset(filter, timezone, Date.now()),
    [filter, timezone]
  );
  const update = (patch: Partial<QueryFilter>) => onChange({ ...filter, timezone, ...patch });

  const applyStartDay = (dayKey: string) => {
    rememberQuickDatePreset(null);
    const range = localInclusiveDaysToUtcRange(dayKey || null, dayInputs.endDay || null, timezone);
    update({
      startUtc: range.startUtc,
      endUtc: dayInputs.endDay ? range.endUtc : filter.endUtc,
      undatedOnly: false
    });
  };

  const applyEndDay = (dayKey: string) => {
    rememberQuickDatePreset(null);
    const range = localInclusiveDaysToUtcRange(dayInputs.startDay || null, dayKey || null, timezone);
    update({
      startUtc: dayInputs.startDay ? range.startUtc : filter.startUtc,
      endUtc: range.endUtc,
      undatedOnly: false
    });
  };

  const applyQuickDate = (preset: QuickDatePresetId) => {
    onChange(applyQuickDatePreset(filter, preset, timezone, Date.now()));
  };

  return (
    <div className="filter-bar">
      <div className="filter-quick-dates" role="group" aria-label="快捷日期筛选">
        <span className="filter-quick-dates-label">快捷日期</span>
        {QUICK_DATE_PRESET_IDS.map((preset) => {
          const isSelected = selectedQuickDatePreset === preset;
          return (
            <button
              key={preset}
              type="button"
              className={`filter-quick-date${isSelected ? ' is-selected' : ''}`}
              aria-pressed={isSelected}
              onClick={() => applyQuickDate(preset)}
            >
              {QUICK_DATE_PRESET_LABELS[preset]}
            </button>
          );
        })}
      </div>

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
          value={dayInputs.startDay}
          onChange={(e) => applyStartDay(e.target.value)}
        />
        <span>至</span>
        <input
          type="date"
          className="input"
          value={dayInputs.endDay}
          onChange={(e) => applyEndDay(e.target.value)}
        />
      </label>

      <label className="filter-group" style={{ cursor: 'pointer' }}>
        <input
          type="checkbox"
          checked={Boolean(filter.undatedOnly)}
          onChange={(e) => {
            rememberQuickDatePreset(null);
            update({
              undatedOnly: e.target.checked,
              startUtc: e.target.checked ? null : filter.startUtc,
              endUtc: e.target.checked ? null : filter.endUtc
            });
          }}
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
          onClick={() => {
            rememberQuickDatePreset('all');
            onChange({
              agent: 'all',
              sourceId: 'all',
              projectKey: 'all',
              model: 'all',
              status: 'all',
              startUtc: null,
              endUtc: null,
              timezone,
              undatedOnly: false,
              search: ''
            });
          }}
        >
          重置筛选
        </button>
        {onExport && (
          <>
            <button className="btn btn-sm" onClick={() => onExport('csv')}>
              {exportCsvLabel}
            </button>
            <button className="btn btn-sm" onClick={() => onExport('json')}>
              {exportJsonLabel}
            </button>
          </>
        )}
      </div>
    </div>
  );
};
