import type { MetricQuality, MetricValue } from './types';

const MAX_FORMATTER_CACHE = 64;
const MAX_WEEK_KEY_CACHE = 2048;

const zhNumberFormatter = new Intl.NumberFormat('zh-CN');
const localTimeFormatterCache = new Map<string, Intl.DateTimeFormat>();
const dayKeyFormatterCache = new Map<string, Intl.DateTimeFormat>();
const weekKeyByDayCache = new Map<string, string>();
let cachedLocalTimezone: string | null = null;

function resolveTimezone(timezone?: string): string {
  return timezone || getLocalTimezone();
}

function getLocalTimeFormatter(tz: string): Intl.DateTimeFormat {
  let fmt = localTimeFormatterCache.get(tz);
  if (!fmt) {
    if (localTimeFormatterCache.size >= MAX_FORMATTER_CACHE) {
      const oldest = localTimeFormatterCache.keys().next().value;
      if (oldest !== undefined) localTimeFormatterCache.delete(oldest);
    }
    fmt = new Intl.DateTimeFormat('zh-CN', {
      timeZone: tz,
      year: 'numeric',
      month: '2-digit',
      day: '2-digit',
      hour: '2-digit',
      minute: '2-digit',
      second: '2-digit',
      hour12: false
    });
    localTimeFormatterCache.set(tz, fmt);
  }
  return fmt;
}

function getDayKeyFormatter(tz: string): Intl.DateTimeFormat {
  let fmt = dayKeyFormatterCache.get(tz);
  if (!fmt) {
    if (dayKeyFormatterCache.size >= MAX_FORMATTER_CACHE) {
      const oldest = dayKeyFormatterCache.keys().next().value;
      if (oldest !== undefined) dayKeyFormatterCache.delete(oldest);
    }
    fmt = new Intl.DateTimeFormat('en-CA', {
      timeZone: tz,
      year: 'numeric',
      month: '2-digit',
      day: '2-digit'
    });
    dayKeyFormatterCache.set(tz, fmt);
  }
  return fmt;
}

export function formatNumber(value: number | null | undefined, quality?: MetricQuality): string {
  if (value === null || value === undefined || Number.isNaN(value)) {
    return '—';
  }
  const formatted = zhNumberFormatter.format(Math.round(value));
  if (quality === 'estimated') {
    return `≈ ${formatted}`;
  }
  return formatted;
}

export function formatExactInteger(value: number | null | undefined): string {
  if (value === null || value === undefined || Number.isNaN(value)) {
    return '—';
  }
  return zhNumberFormatter.format(value);
}

export function formatMetric(metric: MetricValue | null | undefined): string {
  if (!metric || metric.value === null || metric.quality === 'unknown') {
    return '—';
  }
  return formatNumber(metric.value, metric.quality);
}

export function formatPercent(rate: number | null | undefined, quality?: MetricQuality): string {
  if (rate === null || rate === undefined || Number.isNaN(rate)) {
    return '—';
  }
  const pct = (rate * 100).toFixed(2) + '%';
  return quality === 'estimated' ? `≈ ${pct}` : pct;
}

export function formatDurationMs(ms: number | null | undefined): string {
  if (ms === null || ms === undefined || Number.isNaN(ms) || ms < 0) {
    return '—';
  }
  if (ms < 1000) {
    return `${Math.round(ms)} ms`;
  }
  if (ms < 60_000) {
    return `${(ms / 1000).toFixed(2)} s`;
  }
  const mins = Math.floor(ms / 60_000);
  const secs = Math.round((ms % 60_000) / 1000);
  return `${mins}m ${secs}s`;
}

export function formatBytes(bytes: number | null | undefined): string {
  if (bytes === null || bytes === undefined || Number.isNaN(bytes) || bytes < 0) {
    return '—';
  }
  if (bytes === 0) return '0 B';
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(2)} MiB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GiB`;
}

export function formatLocalTime(isoUtc: string | null | undefined, timezone?: string): string {
  if (!isoUtc) return '—';
  const d = new Date(isoUtc);
  if (Number.isNaN(d.getTime())) return '—';
  try {
    return getLocalTimeFormatter(resolveTimezone(timezone)).format(d);
  } catch {
    return d.toISOString();
  }
}

export function formatDayKey(isoUtc: string, timezone?: string): string {
  const d = new Date(isoUtc);
  if (Number.isNaN(d.getTime())) return 'undated';
  try {
    const fmt = getDayKeyFormatter(resolveTimezone(timezone));
    const formatted = fmt.format(d);
    if (/^\d{4}-\d{2}-\d{2}$/.test(formatted)) {
      return formatted;
    }
    const parts = fmt.formatToParts(d);
    const y = parts.find((p) => p.type === 'year')?.value ?? '1970';
    const m = parts.find((p) => p.type === 'month')?.value ?? '01';
    const day = parts.find((p) => p.type === 'day')?.value ?? '01';
    return `${y}-${m}-${day}`;
  } catch {
    return 'undated';
  }
}

export function formatWeekKey(isoUtc: string, timezone?: string): string {
  const dayKey = formatDayKey(isoUtc, timezone);
  if (dayKey === 'undated') return 'undated';
  const cached = weekKeyByDayCache.get(dayKey);
  if (cached) return cached;
  const [y, m, d] = dayKey.split('-').map(Number);
  const dt = new Date(Date.UTC(y, m - 1, d));
  const dayOfWeek = dt.getUTCDay() || 7; // Mon=1 .. Sun=7
  dt.setUTCDate(dt.getUTCDate() - (dayOfWeek - 1));
  const result = `${dt.getUTCFullYear()}-W${String(getIsoWeekNumber(dt)).padStart(2, '0')} (${dt.toISOString().slice(0, 10)})`;
  if (weekKeyByDayCache.size >= MAX_WEEK_KEY_CACHE) {
    const oldest = weekKeyByDayCache.keys().next().value;
    if (oldest !== undefined) weekKeyByDayCache.delete(oldest);
  }
  weekKeyByDayCache.set(dayKey, result);
  return result;
}

function getIsoWeekNumber(dateUtc: Date): number {
  const tmp = new Date(Date.UTC(dateUtc.getUTCFullYear(), dateUtc.getUTCMonth(), dateUtc.getUTCDate()));
  const dayNum = tmp.getUTCDay() || 7;
  tmp.setUTCDate(tmp.getUTCDate() + 4 - dayNum);
  const yearStart = new Date(Date.UTC(tmp.getUTCFullYear(), 0, 1));
  return Math.ceil((((tmp.getTime() - yearStart.getTime()) / 86_400_000) + 1) / 7);
}

export function formatMonthKey(isoUtc: string, timezone?: string): string {
  const dayKey = formatDayKey(isoUtc, timezone);
  if (dayKey === 'undated') return 'undated';
  return dayKey.slice(0, 7);
}

export function getLocalTimezone(): string {
  if (cachedLocalTimezone !== null) {
    return cachedLocalTimezone;
  }
  try {
    cachedLocalTimezone = Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
  } catch {
    cachedLocalTimezone = 'UTC';
  }
  return cachedLocalTimezone;
}
