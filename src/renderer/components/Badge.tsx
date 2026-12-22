import React from 'react';
import {
  AGENT_DISPLAY_NAMES,
  CAPABILITY_LABELS,
  LINK_LEVEL_LABELS,
  QUALITY_LABELS
} from '../../shared/constants';
import type { AgentType, CapabilityState, LinkLevel, MetricQuality, SourceState } from '../../shared/types';

export const QualityBadge: React.FC<{ quality: MetricQuality; title?: string }> = ({ quality, title }) => {
  const cls =
    quality === 'reported'
      ? 'badge-ok'
      : quality === 'derived'
        ? 'badge-info'
        : quality === 'estimated'
          ? 'badge-warn'
          : 'badge-muted';
  const symbol = quality === 'reported' ? '●' : quality === 'derived' ? '◈' : quality === 'estimated' ? '≈' : '?';
  return (
    <span className={`badge ${cls}`} title={title || QUALITY_LABELS[quality]}>
      <span>{symbol}</span>
      <span>{QUALITY_LABELS[quality]}</span>
    </span>
  );
};

export const CapabilityBadge: React.FC<{ state: CapabilityState }> = ({ state }) => {
  const cls =
    state === 'available'
      ? 'badge-ok'
      : state === 'partial'
        ? 'badge-info'
        : state === 'needs_config'
          ? 'badge-warn'
          : 'badge-muted';
  const symbol = state === 'available' ? '✓' : state === 'partial' ? '◐' : state === 'needs_config' ? '⚙' : '—';
  return (
    <span className={`badge ${cls}`}>
      <span>{symbol}</span>
      <span>{CAPABILITY_LABELS[state]}</span>
    </span>
  );
};

export const LinkBadge: React.FC<{ level: LinkLevel }> = ({ level }) => {
  const cls = level === 'exact' ? 'badge-ok' : level === 'inferred' ? 'badge-warn' : 'badge-muted';
  const symbol = level === 'exact' ? '⛓' : level === 'inferred' ? '~' : '○';
  return (
    <span className={`badge ${cls}`}>
      <span>{symbol}</span>
      <span>{LINK_LEVEL_LABELS[level]}</span>
    </span>
  );
};

export const AgentBadge: React.FC<{ agent: AgentType }> = ({ agent }) => {
  const cls = agent === 'codex' ? 'badge-info' : agent === 'cursor' ? 'badge-ok' : 'badge-warn';
  return <span className={`badge ${cls}`}>{AGENT_DISPLAY_NAMES[agent]}</span>;
};

export const SourceStateBadge: React.FC<{ state: SourceState }> = ({ state }) => {
  const map: Record<SourceState, { cls: string; text: string; sym: string }> = {
    active: { cls: 'badge-ok', text: '采集中', sym: '●' },
    paused: { cls: 'badge-warn', text: '已暂停', sym: '❚❚' },
    error: { cls: 'badge-err', text: '异常', sym: '!' },
    offline: { cls: 'badge-muted', text: '目录离线', sym: '○' }
  };
  const m = map[state] ?? { cls: 'badge-muted', text: '状态未知', sym: '?' };
  return (
    <span className={`badge ${m.cls}`}>
      <span>{m.sym}</span>
      <span>{m.text}</span>
    </span>
  );
};
