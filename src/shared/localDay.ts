const DAY_KEY_PATTERN = /^\d{4}-\d{2}-\d{2}$/;
const SEARCH_WINDOW_MS = 48 * 60 * 60 * 1000;
const LAST_7_DAYS_INCLUSIVE = 7;
const LAST_30_DAYS_INCLUSIVE = 30;
const ISO_MONDAY = 1;
const ISO_SUNDAY = 7;
const dayKeyFormatterCache = new Map<string, Intl.DateTimeFormat>();

export const QUICK_DATE_PRESET_IDS = [
  'today',
  'yesterday',
  'thisWeek',
  'thisMonth',
  'last7Days',
  'last30Days',
  'all'
] as const;

export type QuickDatePresetId = (typeof QUICK_DATE_PRESET_IDS)[number];

export const QUICK_DATE_PRESET_LABELS: Record<QuickDatePresetId, string> = {
  today: '今天',
  yesterday: '昨天',
  thisWeek: '本周（周一）',
  thisMonth: '本月',
  last7Days: '近7天',
  last30Days: '近30天',
  all: '全部'
};

const QUICK_DATE_MATCH_PRIORITY: QuickDatePresetId[] = [
  'today',
  'yesterday',
  'thisWeek',
  'thisMonth',
  'last7Days',
  'last30Days',
  'all'
];

export interface LocalDayUtcRange {
  startUtc: string | null;
  endUtc: string | null;
  timezone: string;
}

export interface QuickDateLocalDays {
  startDay: string;
  endDay: string;
}

export interface QuickDateFilterFields {
  startUtc?: string | null;
  endUtc?: string | null;
  timezone?: string;
  undatedOnly?: boolean;
}

let rememberedQuickDatePreset: QuickDatePresetId | null = null;

function resolveSafeTimezone(timezone?: string): string {
  const candidate = timezone && timezone.trim() ? timezone.trim() : 'UTC';
  try {
    Intl.DateTimeFormat('en-CA', { timeZone: candidate }).format(new Date(0));
    return candidate;
  } catch {
    return 'UTC';
  }
}

function getDayKeyFormatter(timezone: string): Intl.DateTimeFormat {
  const cached = dayKeyFormatterCache.get(timezone);
  if (cached) {
    return cached;
  }
  const formatter = new Intl.DateTimeFormat('en-CA', {
    timeZone: timezone,
    year: 'numeric',
    month: '2-digit',
    day: '2-digit'
  });
  dayKeyFormatterCache.set(timezone, formatter);
  return formatter;
}

export function isLocalDayKey(value: string | null | undefined): value is string {
  return typeof value === 'string' && DAY_KEY_PATTERN.test(value);
}

export function formatLocalDayKeyFromUtcMs(utcMs: number, timezone?: string): string {
  const tz = resolveSafeTimezone(timezone);
  const date = new Date(utcMs);
  if (Number.isNaN(date.getTime())) {
    return '';
  }
  const formatted = getDayKeyFormatter(tz).format(date);
  if (DAY_KEY_PATTERN.test(formatted)) {
    return formatted;
  }
  const parts = getDayKeyFormatter(tz).formatToParts(date);
  const year = parts.find((part) => part.type === 'year')?.value ?? '';
  const month = parts.find((part) => part.type === 'month')?.value ?? '';
  const day = parts.find((part) => part.type === 'day')?.value ?? '';
  if (!year || !month || !day) {
    return '';
  }
  return `${year}-${month}-${day}`;
}

export function formatLocalDayKeyFromUtcIso(isoUtc: string | null | undefined, timezone?: string): string {
  if (!isoUtc) {
    return '';
  }
  const utcMs = Date.parse(isoUtc);
  if (Number.isNaN(utcMs)) {
    return '';
  }
  return formatLocalDayKeyFromUtcMs(utcMs, timezone);
}

export function addLocalCalendarDays(dayKey: string, dayDelta: number): string {
  if (!isLocalDayKey(dayKey)) {
    return '';
  }
  const year = Number(dayKey.slice(0, 4));
  const month = Number(dayKey.slice(5, 7));
  const day = Number(dayKey.slice(8, 10));
  const shifted = new Date(Date.UTC(year, month - 1, day + dayDelta));
  const nextYear = String(shifted.getUTCFullYear()).padStart(4, '0');
  const nextMonth = String(shifted.getUTCMonth() + 1).padStart(2, '0');
  const nextDay = String(shifted.getUTCDate()).padStart(2, '0');
  return `${nextYear}-${nextMonth}-${nextDay}`;
}

export function localDayStartUtcMs(dayKey: string, timezone?: string): number | null {
  if (!isLocalDayKey(dayKey)) {
    return null;
  }
  const tz = resolveSafeTimezone(timezone);
  const year = Number(dayKey.slice(0, 4));
  const month = Number(dayKey.slice(5, 7));
  const day = Number(dayKey.slice(8, 10));
  const utcGuess = Date.UTC(year, month - 1, day);
  let low = utcGuess - SEARCH_WINDOW_MS;
  let high = utcGuess + SEARCH_WINDOW_MS;
  while (low < high) {
    const mid = Math.floor((low + high) / 2);
    const midKey = formatLocalDayKeyFromUtcMs(mid, tz);
    if (!midKey || midKey < dayKey) {
      low = mid + 1;
    } else {
      high = mid;
    }
  }
  const resolvedKey = formatLocalDayKeyFromUtcMs(low, tz);
  if (resolvedKey !== dayKey) {
    return null;
  }
  return low;
}

export function localDayStartUtcIso(dayKey: string, timezone?: string): string | null {
  const utcMs = localDayStartUtcMs(dayKey, timezone);
  if (utcMs === null) {
    return null;
  }
  return new Date(utcMs).toISOString();
}

export function localInclusiveDaysToUtcRange(
  startDay: string | null | undefined,
  endDay: string | null | undefined,
  timezone?: string
): LocalDayUtcRange {
  const tz = resolveSafeTimezone(timezone);
  const startUtc = isLocalDayKey(startDay) ? localDayStartUtcIso(startDay, tz) : null;
  const exclusiveEndDay = isLocalDayKey(endDay) ? addLocalCalendarDays(endDay, 1) : '';
  const endUtc = exclusiveEndDay ? localDayStartUtcIso(exclusiveEndDay, tz) : null;
  return { startUtc, endUtc, timezone: tz };
}

export function utcRangeToLocalDayInputs(
  startUtc: string | null | undefined,
  endUtc: string | null | undefined,
  timezone?: string
): { startDay: string; endDay: string } {
  const tz = resolveSafeTimezone(timezone);
  const startDay = formatLocalDayKeyFromUtcIso(startUtc, tz);
  if (!endUtc) {
    return { startDay, endDay: '' };
  }
  const endMs = Date.parse(endUtc);
  if (Number.isNaN(endMs)) {
    return { startDay, endDay: '' };
  }
  const endDay = formatLocalDayKeyFromUtcMs(endMs - 1, tz);
  return { startDay, endDay };
}

export function localDayClickToUtcRange(dayKey: string, timezone?: string): LocalDayUtcRange {
  return localInclusiveDaysToUtcRange(dayKey, dayKey, timezone);
}

export function currentLocalDayKey(timezone?: string, nowUtcMs: number = Date.now()): string {
  return formatLocalDayKeyFromUtcMs(nowUtcMs, timezone);
}

export function localIsoWeekday(dayKey: string): number | null {
  if (!isLocalDayKey(dayKey)) {
    return null;
  }
  const year = Number(dayKey.slice(0, 4));
  const month = Number(dayKey.slice(5, 7));
  const day = Number(dayKey.slice(8, 10));
  const weekday = new Date(Date.UTC(year, month - 1, day)).getUTCDay();
  return weekday === 0 ? ISO_SUNDAY : weekday;
}

export function startOfLocalWeekMonday(dayKey: string): string {
  const weekday = localIsoWeekday(dayKey);
  if (weekday === null) {
    return '';
  }
  return addLocalCalendarDays(dayKey, ISO_MONDAY - weekday);
}

export function startOfLocalMonth(dayKey: string): string {
  if (!isLocalDayKey(dayKey)) {
    return '';
  }
  return `${dayKey.slice(0, 7)}-01`;
}

export function nextLocalDayStartUtcMs(nowUtcMs: number, timezone?: string): number | null {
  const today = currentLocalDayKey(timezone, nowUtcMs);
  if (!today) {
    return null;
  }
  const tomorrow = addLocalCalendarDays(today, 1);
  const tomorrowStart = localDayStartUtcMs(tomorrow, timezone);
  if (tomorrowStart !== null && tomorrowStart > nowUtcMs) {
    return tomorrowStart;
  }
  return null;
}

export function msUntilNextLocalDay(nowUtcMs: number, timezone?: string): number {
  const nextStart = nextLocalDayStartUtcMs(nowUtcMs, timezone);
  if (nextStart === null) {
    return SEARCH_WINDOW_MS;
  }
  return Math.max(1, nextStart - nowUtcMs);
}

export function resolveQuickDatePresetLocalDays(
  preset: QuickDatePresetId,
  timezone?: string,
  nowUtcMs: number = Date.now()
): QuickDateLocalDays {
  if (preset === 'all') {
    return { startDay: '', endDay: '' };
  }
  const today = currentLocalDayKey(timezone, nowUtcMs);
  if (!today) {
    return { startDay: '', endDay: '' };
  }
  if (preset === 'today') {
    return { startDay: today, endDay: today };
  }
  if (preset === 'yesterday') {
    const yesterday = addLocalCalendarDays(today, -1);
    return { startDay: yesterday, endDay: yesterday };
  }
  if (preset === 'thisWeek') {
    return { startDay: startOfLocalWeekMonday(today), endDay: today };
  }
  if (preset === 'thisMonth') {
    return { startDay: startOfLocalMonth(today), endDay: today };
  }
  if (preset === 'last7Days') {
    return { startDay: addLocalCalendarDays(today, 1 - LAST_7_DAYS_INCLUSIVE), endDay: today };
  }
  return { startDay: addLocalCalendarDays(today, 1 - LAST_30_DAYS_INCLUSIVE), endDay: today };
}

export function resolveQuickDatePresetUtcRange(
  preset: QuickDatePresetId,
  timezone?: string,
  nowUtcMs: number = Date.now()
): LocalDayUtcRange {
  const tz = resolveSafeTimezone(timezone);
  if (preset === 'all') {
    return { startUtc: null, endUtc: null, timezone: tz };
  }
  const days = resolveQuickDatePresetLocalDays(preset, tz, nowUtcMs);
  return localInclusiveDaysToUtcRange(days.startDay, days.endDay, tz);
}

export function rememberQuickDatePreset(preset: QuickDatePresetId | null): void {
  rememberedQuickDatePreset = preset;
}

export function readRememberedQuickDatePreset(): QuickDatePresetId | null {
  return rememberedQuickDatePreset;
}

export function isQuickDatePresetId(value: string | null | undefined): value is QuickDatePresetId {
  return typeof value === 'string' && (QUICK_DATE_PRESET_IDS as readonly string[]).includes(value);
}

function filterHasEmptyDateRange(filter: QuickDateFilterFields): boolean {
  return !filter.startUtc && !filter.endUtc && !filter.undatedOnly;
}

export function filterMatchesQuickDatePreset(
  filter: QuickDateFilterFields,
  preset: QuickDatePresetId,
  timezone?: string,
  nowUtcMs: number = Date.now()
): boolean {
  if (filter.undatedOnly) {
    return false;
  }
  const range = resolveQuickDatePresetUtcRange(preset, timezone ?? filter.timezone, nowUtcMs);
  if (preset === 'all') {
    return filterHasEmptyDateRange(filter);
  }
  return filter.startUtc === range.startUtc && filter.endUtc === range.endUtc;
}

export function matchQuickDatePreset(
  filter: QuickDateFilterFields,
  timezone?: string,
  nowUtcMs: number = Date.now()
): QuickDatePresetId | null {
  const tz = timezone ?? filter.timezone;
  const remembered = rememberedQuickDatePreset;
  if (remembered && filterMatchesQuickDatePreset(filter, remembered, tz, nowUtcMs)) {
    return remembered;
  }
  for (const preset of QUICK_DATE_MATCH_PRIORITY) {
    if (filterMatchesQuickDatePreset(filter, preset, tz, nowUtcMs)) {
      return preset;
    }
  }
  return null;
}

export function applyQuickDatePreset<T extends QuickDateFilterFields>(
  filter: T,
  preset: QuickDatePresetId,
  timezone?: string,
  nowUtcMs: number = Date.now()
): T {
  const tz = resolveSafeTimezone(timezone ?? filter.timezone);
  const range = resolveQuickDatePresetUtcRange(preset, tz, nowUtcMs);
  rememberQuickDatePreset(preset);
  return {
    ...filter,
    timezone: tz,
    startUtc: range.startUtc,
    endUtc: range.endUtc,
    undatedOnly: false
  };
}

export function rollQuickDatePresetFilter<T extends QuickDateFilterFields>(
  filter: T,
  previousNowUtcMs: number,
  currentNowUtcMs: number,
  timezone?: string
): T {
  const tz = resolveSafeTimezone(timezone ?? filter.timezone);
  const previousDay = currentLocalDayKey(tz, previousNowUtcMs);
  const currentDay = currentLocalDayKey(tz, currentNowUtcMs);
  if (!previousDay || !currentDay || previousDay === currentDay) {
    return filter;
  }
  const remembered = rememberedQuickDatePreset;
  if (!remembered || remembered === 'all') {
    return filter;
  }
  if (!filterMatchesQuickDatePreset(filter, remembered, tz, previousNowUtcMs)) {
    return filter;
  }
  if (filterMatchesQuickDatePreset(filter, remembered, tz, currentNowUtcMs)) {
    return filter;
  }
  return applyQuickDatePreset(filter, remembered, tz, currentNowUtcMs);
}
