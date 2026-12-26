import { AGENT_DISPLAY_NAMES } from '../../shared/constants';
import {
  addLocalCalendarDays,
  isLocalDayKey,
  localIsoWeekday,
  startOfLocalMonth,
  startOfLocalWeekMonday,
  utcRangeToLocalDayInputs
} from '../../shared/localDay';
import type {
  AgentType,
  OverviewDashboard,
  OverviewDashboardDay,
  OverviewDashboardRank,
  QueryFilter
} from '../../shared/types';

export const HEATMAP_DAY_COUNT = 365;
export const RECENT_CHART_DAY_OPTIONS = [7, 30] as const;
export const WEEKDAY_LABELS_MONDAY_FIRST = ['一', '二', '三', '四', '五', '六', '日'] as const;
export const UNKNOWN_DASHBOARD_TEXT = '—';
export const UNLABELED_RANK_LABEL = '未标注';

export type RecentChartDayCount = (typeof RECENT_CHART_DAY_OPTIONS)[number];
export type RankingDimension = 'agent' | 'model' | 'project';

export interface DashboardAmountTotals {
  input: number | null;
  output: number | null;
  total: number | null;
  cacheRead: number | null;
  recordCount: number | null;
  presentDayCount: number;
}

export interface PeriodSnapshot {
  dateLabel: string;
  totals: DashboardAmountTotals;
}

export interface FixedPeriodSummary {
  today: PeriodSnapshot;
  yesterday: PeriodSnapshot;
  week: PeriodSnapshot;
  month: PeriodSnapshot;
  todayChangeRatio: number | null;
  todayChangeDelta: number | null;
}

export interface HeatmapCell {
  date: string | null;
  inRange: boolean;
  weekdayIndex: number;
  day: OverviewDashboardDay | null;
}

export interface HeatmapWeekColumn {
  days: HeatmapCell[];
  monthLabel: string | null;
}

export interface YearHeatmapGrid {
  startDate: string;
  endDate: string;
  weeks: HeatmapWeekColumn[];
  knownTotals: number[];
}

export interface RankingViewRow {
  key: string;
  label: string;
  total: number;
  recordCount: number;
  share: number | null;
  canFilter: boolean;
  isSelected: boolean;
}

const AGENT_TYPES: readonly AgentType[] = ['codex', 'cursor', 'antigravity'];

export function isAgentType(value: string): value is AgentType {
  return (AGENT_TYPES as readonly string[]).includes(value);
}

export function isOverviewDashboard(value: unknown): value is OverviewDashboard {
  if (!value || typeof value !== 'object') {
    return false;
  }
  const dashboard = value as OverviewDashboard;
  return (
    isLocalDayKey(dashboard.today) &&
    Array.isArray(dashboard.days) &&
    Array.isArray(dashboard.excludedAgents) &&
    Boolean(dashboard.rankings) &&
    Array.isArray(dashboard.rankings.agent) &&
    Array.isArray(dashboard.rankings.model) &&
    Array.isArray(dashboard.rankings.project)
  );
}

export function isFiniteDashboardNumber(value: unknown): value is number {
  return typeof value === 'number' && Number.isFinite(value);
}

export function readDashboardDay(value: unknown): OverviewDashboardDay | null {
  if (!value || typeof value !== 'object') {
    return null;
  }
  const day = value as OverviewDashboardDay;
  if (!isLocalDayKey(day.date)) {
    return null;
  }
  if (
    !isFiniteDashboardNumber(day.input) ||
    !isFiniteDashboardNumber(day.output) ||
    !isFiniteDashboardNumber(day.total) ||
    !isFiniteDashboardNumber(day.recordCount)
  ) {
    return null;
  }
  const cacheRead = day.cacheRead === null ? null : isFiniteDashboardNumber(day.cacheRead) ? day.cacheRead : null;
  return {
    date: day.date,
    input: day.input,
    output: day.output,
    total: day.total,
    recordCount: day.recordCount,
    cacheRead
  };
}

export function indexDashboardDays(days: unknown): Map<string, OverviewDashboardDay> {
  const indexed = new Map<string, OverviewDashboardDay>();
  if (!Array.isArray(days)) {
    return indexed;
  }
  for (const item of days) {
    const day = readDashboardDay(item);
    if (!day) {
      continue;
    }
    indexed.set(day.date, day);
  }
  return indexed;
}

export function lookupDashboardDay(
  indexedDays: Map<string, OverviewDashboardDay>,
  date: string
): OverviewDashboardDay | null {
  if (!isLocalDayKey(date)) {
    return null;
  }
  return indexedDays.get(date) ?? null;
}

export function emptyDashboardTotals(): DashboardAmountTotals {
  return {
    input: null,
    output: null,
    total: null,
    cacheRead: null,
    recordCount: null,
    presentDayCount: 0
  };
}

export function totalsFromDay(day: OverviewDashboardDay | null): DashboardAmountTotals {
  if (!day) {
    return emptyDashboardTotals();
  }
  return {
    input: day.input,
    output: day.output,
    total: day.total,
    cacheRead: day.cacheRead,
    recordCount: day.recordCount,
    presentDayCount: 1
  };
}

function addKnownAmount(current: number | null, next: number): number {
  return (current ?? 0) + next;
}

export function sumDashboardDays(days: Array<OverviewDashboardDay | null>): DashboardAmountTotals {
  const presentDays = days.filter((day): day is OverviewDashboardDay => day !== null);
  if (presentDays.length === 0) {
    return emptyDashboardTotals();
  }
  let input: number | null = null;
  let output: number | null = null;
  let total: number | null = null;
  let recordCount: number | null = null;
  let cacheRead: number | null = 0;
  let cacheComplete = true;
  for (const day of presentDays) {
    input = addKnownAmount(input, day.input);
    output = addKnownAmount(output, day.output);
    total = addKnownAmount(total, day.total);
    recordCount = addKnownAmount(recordCount, day.recordCount);
    if (day.cacheRead === null) {
      cacheComplete = false;
    } else if (cacheComplete) {
      cacheRead = addKnownAmount(cacheRead, day.cacheRead);
    }
  }
  return {
    input,
    output,
    total,
    cacheRead: cacheComplete ? cacheRead : null,
    recordCount,
    presentDayCount: presentDays.length
  };
}

export function listInclusiveDayKeys(startDate: string, endDate: string): string[] {
  if (!isLocalDayKey(startDate) || !isLocalDayKey(endDate) || startDate > endDate) {
    return [];
  }
  const dates: string[] = [];
  let cursor = startDate;
  while (cursor && cursor <= endDate) {
    dates.push(cursor);
    const next = addLocalCalendarDays(cursor, 1);
    if (!next || next === cursor) {
      break;
    }
    cursor = next;
  }
  return dates;
}

export function collectDaysInRange(
  indexedDays: Map<string, OverviewDashboardDay>,
  startDate: string,
  endDate: string
): Array<OverviewDashboardDay | null> {
  return listInclusiveDayKeys(startDate, endDate).map((date) => lookupDashboardDay(indexedDays, date));
}

export function weekdayMondayFirst(dayKey: string): number | null {
  const weekday = localIsoWeekday(dayKey);
  if (weekday === null) {
    return null;
  }
  return weekday - 1;
}

export function startOfWeekMonday(dayKey: string): string {
  return startOfLocalWeekMonday(dayKey);
}

export function startOfMonth(dayKey: string): string {
  return startOfLocalMonth(dayKey);
}

export function computeTodayChange(
  todayTotal: number | null,
  yesterdayTotal: number | null
): { delta: number | null; ratio: number | null } {
  if (todayTotal === null || yesterdayTotal === null) {
    return { delta: null, ratio: null };
  }
  const delta = todayTotal - yesterdayTotal;
  if (yesterdayTotal === 0) {
    return { delta, ratio: null };
  }
  return { delta, ratio: delta / yesterdayTotal };
}

export function buildFixedPeriodSummary(
  today: string,
  indexedDays: Map<string, OverviewDashboardDay>
): FixedPeriodSummary {
  const yesterdayDate = addLocalCalendarDays(today, -1);
  const weekStart = startOfWeekMonday(today);
  const monthStart = startOfMonth(today);
  const todayTotals = totalsFromDay(lookupDashboardDay(indexedDays, today));
  const yesterdayTotals = totalsFromDay(lookupDashboardDay(indexedDays, yesterdayDate));
  const weekTotals = sumDashboardDays(collectDaysInRange(indexedDays, weekStart, today));
  const monthTotals = sumDashboardDays(collectDaysInRange(indexedDays, monthStart, today));
  const change = computeTodayChange(todayTotals.total, yesterdayTotals.total);
  return {
    today: { dateLabel: today, totals: todayTotals },
    yesterday: { dateLabel: yesterdayDate, totals: yesterdayTotals },
    week: { dateLabel: `${weekStart} 至 ${today}`, totals: weekTotals },
    month: { dateLabel: `${monthStart} 至 ${today}`, totals: monthTotals },
    todayChangeRatio: change.ratio,
    todayChangeDelta: change.delta
  };
}

export function resolveCurrentRangeDayBounds(
  filter: QueryFilter,
  timezone: string
): { startDay: string; endDay: string; undatedOnly: boolean } {
  if (filter.undatedOnly) {
    return { startDay: '', endDay: '', undatedOnly: true };
  }
  const inputs = utcRangeToLocalDayInputs(filter.startUtc, filter.endUtc, timezone);
  return {
    startDay: inputs.startDay,
    endDay: inputs.endDay,
    undatedOnly: false
  };
}

export function dayMatchesCurrentRange(
  date: string,
  bounds: { startDay: string; endDay: string; undatedOnly: boolean }
): boolean {
  if (bounds.undatedOnly || !isLocalDayKey(date)) {
    return false;
  }
  if (bounds.startDay && date < bounds.startDay) {
    return false;
  }
  if (bounds.endDay && date > bounds.endDay) {
    return false;
  }
  return true;
}

export function summarizeCurrentRange(
  dashboard: OverviewDashboard,
  filter: QueryFilter,
  timezone: string
): DashboardAmountTotals {
  if (filter.undatedOnly) {
    return emptyDashboardTotals();
  }
  const indexedDays = indexDashboardDays(dashboard.days);
  const bounds = resolveCurrentRangeDayBounds(filter, timezone);
  const matched = Array.from(indexedDays.values()).filter((day) => dayMatchesCurrentRange(day.date, bounds));
  return sumDashboardDays(matched);
}

export function listRecentChartDates(today: string, dayCount: RecentChartDayCount): string[] {
  if (!isLocalDayKey(today) || dayCount <= 0) {
    return [];
  }
  const startDate = addLocalCalendarDays(today, 1 - dayCount);
  return listInclusiveDayKeys(startDate, today);
}

export function buildRecentChartDays(
  today: string,
  dayCount: RecentChartDayCount,
  indexedDays: Map<string, OverviewDashboardDay>
): Array<{ date: string; day: OverviewDashboardDay | null }> {
  return listRecentChartDates(today, dayCount).map((date) => ({
    date,
    day: lookupDashboardDay(indexedDays, date)
  }));
}

function monthLabelFromDay(dayKey: string): string {
  return `${Number(dayKey.slice(5, 7))}月`;
}

export function buildYearHeatmapGrid(
  today: string,
  indexedDays: Map<string, OverviewDashboardDay>
): YearHeatmapGrid {
  if (!isLocalDayKey(today)) {
    return { startDate: '', endDate: '', weeks: [], knownTotals: [] };
  }
  const startDate = addLocalCalendarDays(today, 1 - HEATMAP_DAY_COUNT);
  const gridStart = startOfWeekMonday(startDate);
  const weeks: HeatmapWeekColumn[] = [];
  const knownTotals: number[] = [];
  let cursor = gridStart;
  let previousMonth = '';
  while (cursor && cursor <= today) {
    const days: HeatmapCell[] = [];
    let monthLabel: string | null = null;
    for (let weekdayIndex = 0; weekdayIndex < 7; weekdayIndex += 1) {
      const date = addLocalCalendarDays(cursor, weekdayIndex);
      const inRange = Boolean(date && date >= startDate && date <= today);
      const day = inRange ? lookupDashboardDay(indexedDays, date) : null;
      if (inRange && day) {
        knownTotals.push(day.total);
      }
      if (inRange && date.slice(8, 10) === '01') {
        const month = date.slice(0, 7);
        if (month !== previousMonth) {
          monthLabel = monthLabelFromDay(date);
          previousMonth = month;
        }
      }
      days.push({
        date: inRange ? date : date || null,
        inRange,
        weekdayIndex,
        day
      });
    }
    if (!monthLabel && weeks.length === 0) {
      monthLabel = monthLabelFromDay(startDate);
      previousMonth = startDate.slice(0, 7);
    }
    weeks.push({ days, monthLabel });
    const nextWeek = addLocalCalendarDays(cursor, 7);
    if (!nextWeek || nextWeek === cursor) {
      break;
    }
    cursor = nextWeek;
  }
  return { startDate, endDate: today, weeks, knownTotals };
}

export function heatmapLevel(total: number | null, knownTotals: number[]): number | null {
  if (total === null) {
    return null;
  }
  if (total <= 0) {
    return 0;
  }
  const positive = knownTotals.filter((value) => value > 0).sort((left, right) => left - right);
  if (positive.length === 0) {
    return 1;
  }
  const rank = positive.findIndex((value) => value >= total);
  const index = rank < 0 ? positive.length - 1 : rank;
  const ratio = (index + 1) / positive.length;
  if (ratio <= 0.25) {
    return 1;
  }
  if (ratio <= 0.5) {
    return 2;
  }
  if (ratio <= 0.75) {
    return 3;
  }
  return 4;
}

export function formatExcludedAgentLabel(agent: string): string {
  if (isAgentType(agent)) {
    return AGENT_DISPLAY_NAMES[agent];
  }
  return agent;
}

export function rankingShare(total: number, rankingTotal: number): number | null {
  if (!Number.isFinite(total) || !Number.isFinite(rankingTotal) || rankingTotal <= 0) {
    return null;
  }
  return total / rankingTotal;
}

export function canFilterRanking(dimension: RankingDimension, key: string): boolean {
  const trimmed = key.trim();
  if (!trimmed) {
    return false;
  }
  if (dimension === 'agent') {
    return isAgentType(trimmed);
  }
  return true;
}

export function isRankingSelected(dimension: RankingDimension, key: string, filter: QueryFilter): boolean {
  if (dimension === 'agent') {
    return filter.agent === key;
  }
  if (dimension === 'model') {
    return filter.model === key;
  }
  return filter.projectKey === key;
}

export function buildRankingRows(
  dimension: RankingDimension,
  ranks: OverviewDashboardRank[],
  filter: QueryFilter
): RankingViewRow[] {
  const rankingTotal = ranks.reduce((sum, rank) => sum + (Number.isFinite(rank.total) ? rank.total : 0), 0);
  return ranks.map((rank) => {
    const key = typeof rank.key === 'string' ? rank.key : '';
    const label = rank.label?.trim() ? rank.label : UNLABELED_RANK_LABEL;
    return {
      key,
      label,
      total: Number.isFinite(rank.total) ? rank.total : 0,
      recordCount: Number.isFinite(rank.recordCount) ? rank.recordCount : 0,
      share: rankingShare(rank.total, rankingTotal),
      canFilter: canFilterRanking(dimension, key),
      isSelected: isRankingSelected(dimension, key, filter)
    };
  });
}

export function applyRankingFilter(
  filter: QueryFilter,
  dimension: RankingDimension,
  key: string
): QueryFilter {
  if (!canFilterRanking(dimension, key)) {
    return filter;
  }
  if (dimension === 'agent' && isAgentType(key)) {
    return { ...filter, agent: filter.agent === key ? 'all' : key };
  }
  if (dimension === 'model') {
    return { ...filter, model: filter.model === key ? 'all' : key };
  }
  if (dimension === 'project') {
    return { ...filter, projectKey: filter.projectKey === key ? 'all' : key };
  }
  return filter;
}

export function coverageDaySpan(days: OverviewDashboardDay[]): string {
  const validDays = days
    .map((day) => readDashboardDay(day))
    .filter((day): day is OverviewDashboardDay => day !== null)
    .sort((left, right) => left.date.localeCompare(right.date));
  if (validDays.length === 0) {
    return '暂无按日覆盖';
  }
  return `${validDays[0].date} 至 ${validDays[validDays.length - 1].date}`;
}

export function formatChangeRatio(ratio: number | null, delta: number | null): string {
  if (delta === null) {
    return UNKNOWN_DASHBOARD_TEXT;
  }
  if (ratio === null) {
    if (delta === 0) {
      return '较昨日持平';
    }
    return delta > 0 ? '较昨日上升' : '较昨日下降';
  }
  const percent = Math.abs(ratio * 100).toFixed(1);
  if (ratio > 0) {
    return `较昨日 +${percent}%`;
  }
  if (ratio < 0) {
    return `较昨日 -${percent}%`;
  }
  return '较昨日持平';
}
