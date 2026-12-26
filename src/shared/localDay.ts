const DAY_KEY_PATTERN = /^\d{4}-\d{2}-\d{2}$/;
const SEARCH_WINDOW_MS = 48 * 60 * 60 * 1000;
const dayKeyFormatterCache = new Map<string, Intl.DateTimeFormat>();

export interface LocalDayUtcRange {
  startUtc: string | null;
  endUtc: string | null;
  timezone: string;
}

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
