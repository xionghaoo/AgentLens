import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { afterEach, describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const SRC_DIR = join(TEST_DIR, '..');

async function importTsModule(relativePath) {
  const absolutePath = join(SRC_DIR, relativePath);
  try {
    return await import(pathToFileURL(absolutePath).href);
  } catch (firstError) {
    const typescript = await import('typescript').catch(() => null);
    if (!typescript) {
      throw firstError;
    }
    const source = readFileSync(absolutePath, 'utf8');
    const transpiled = typescript.transpileModule(source, {
      compilerOptions: {
        module: typescript.ModuleKind.ESNext,
        target: typescript.ScriptTarget.ES2022
      },
      fileName: absolutePath
    });
    const encoded = Buffer.from(transpiled.outputText, 'utf8').toString('base64');
    return import(`data:text/javascript;base64,${encoded}`);
  }
}

function shanghaiNoonUtcMs(dayKey) {
  return Date.parse(`${dayKey}T04:00:00.000Z`);
}

function newYorkAfternoonUtcMs(dayKey) {
  return Date.parse(`${dayKey}T20:00:00.000Z`);
}

function createFilter(overrides = {}) {
  return {
    agent: 'cursor',
    sourceId: 'src-1',
    projectKey: 'demo-project',
    model: 'gpt-test',
    status: 'all',
    startUtc: null,
    endUtc: null,
    timezone: 'Asia/Shanghai',
    undatedOnly: false,
    search: 'session-keep',
    ...overrides
  };
}

const localDay = await importTsModule('shared/localDay.ts');

afterEach(() => {
  localDay.rememberQuickDatePreset(null);
});

describe('quick date calendar boundaries', () => {
  it('uses local natural days including today for last 7 and last 30 days', () => {
    const nowUtcMs = shanghaiNoonUtcMs('2026-12-26');
    assert.deepEqual(localDay.resolveQuickDatePresetLocalDays('today', 'Asia/Shanghai', nowUtcMs), {
      startDay: '2026-12-26',
      endDay: '2026-12-26'
    });
    assert.deepEqual(localDay.resolveQuickDatePresetLocalDays('yesterday', 'Asia/Shanghai', nowUtcMs), {
      startDay: '2026-12-25',
      endDay: '2026-12-25'
    });
    assert.deepEqual(localDay.resolveQuickDatePresetLocalDays('last7Days', 'Asia/Shanghai', nowUtcMs), {
      startDay: '2026-12-20',
      endDay: '2026-12-26'
    });
    assert.deepEqual(localDay.resolveQuickDatePresetLocalDays('last30Days', 'Asia/Shanghai', nowUtcMs), {
      startDay: '2026-11-27',
      endDay: '2026-12-26'
    });
  });

  it('starts this week on Monday and this month on the first local day', () => {
    const sundayNow = shanghaiNoonUtcMs('2026-12-27');
    const mondayNow = shanghaiNoonUtcMs('2026-12-28');
    assert.equal(localDay.localIsoWeekday('2026-12-27'), 7);
    assert.equal(localDay.localIsoWeekday('2026-12-28'), 1);
    assert.deepEqual(localDay.resolveQuickDatePresetLocalDays('thisWeek', 'Asia/Shanghai', sundayNow), {
      startDay: '2026-12-21',
      endDay: '2026-12-27'
    });
    assert.deepEqual(localDay.resolveQuickDatePresetLocalDays('thisWeek', 'Asia/Shanghai', mondayNow), {
      startDay: '2026-12-28',
      endDay: '2026-12-28'
    });
    assert.deepEqual(localDay.resolveQuickDatePresetLocalDays('thisMonth', 'Asia/Shanghai', sundayNow), {
      startDay: '2026-12-01',
      endDay: '2026-12-27'
    });
  });

  it('crosses the year boundary for week, yesterday and rolling windows', () => {
    const nowUtcMs = shanghaiNoonUtcMs('2027-01-01');
    assert.deepEqual(localDay.resolveQuickDatePresetLocalDays('yesterday', 'Asia/Shanghai', nowUtcMs), {
      startDay: '2026-12-31',
      endDay: '2026-12-31'
    });
    assert.deepEqual(localDay.resolveQuickDatePresetLocalDays('thisWeek', 'Asia/Shanghai', nowUtcMs), {
      startDay: '2026-12-28',
      endDay: '2027-01-01'
    });
    assert.deepEqual(localDay.resolveQuickDatePresetLocalDays('thisMonth', 'Asia/Shanghai', nowUtcMs), {
      startDay: '2027-01-01',
      endDay: '2027-01-01'
    });
    assert.deepEqual(localDay.resolveQuickDatePresetLocalDays('last7Days', 'Asia/Shanghai', nowUtcMs), {
      startDay: '2026-12-26',
      endDay: '2027-01-01'
    });
    assert.deepEqual(localDay.resolveQuickDatePresetLocalDays('last30Days', 'Asia/Shanghai', nowUtcMs), {
      startDay: '2026-12-03',
      endDay: '2027-01-01'
    });
  });

  it('keeps America/New_York spring-forward inside last 7 days as a 23-hour local day', () => {
    const nowUtcMs = newYorkAfternoonUtcMs('2026-03-10');
    const range = localDay.resolveQuickDatePresetUtcRange('last7Days', 'America/New_York', nowUtcMs);
    assert.equal(range.startUtc, '2026-03-04T05:00:00.000Z');
    assert.equal(range.endUtc, '2026-03-11T04:00:00.000Z');
    const durationHours = (Date.parse(range.endUtc) - Date.parse(range.startUtc)) / 3_600_000;
    assert.equal(durationHours, 167);
    const springDay = localDay.localDayClickToUtcRange('2026-03-08', 'America/New_York');
    assert.equal((Date.parse(springDay.endUtc) - Date.parse(springDay.startUtc)) / 3_600_000, 23);
  });

  it('keeps America/New_York fall-back inside this week as a 25-hour local day', () => {
    const nowUtcMs = newYorkAfternoonUtcMs('2026-11-02');
    const week = localDay.resolveQuickDatePresetLocalDays('thisWeek', 'America/New_York', nowUtcMs);
    assert.deepEqual(week, { startDay: '2026-11-02', endDay: '2026-11-02' });
    const sundayNow = newYorkAfternoonUtcMs('2026-11-01');
    const sundayWeek = localDay.resolveQuickDatePresetUtcRange('thisWeek', 'America/New_York', sundayNow);
    assert.equal(sundayWeek.startUtc, '2026-10-26T04:00:00.000Z');
    assert.equal(sundayWeek.endUtc, '2026-11-02T05:00:00.000Z');
    const fallDay = localDay.localDayClickToUtcRange('2026-11-01', 'America/New_York');
    assert.equal((Date.parse(fallDay.endUtc) - Date.parse(fallDay.startUtc)) / 3_600_000, 25);
  });

  it('computes remaining milliseconds until the next local midnight', () => {
    const nowUtcMs = Date.parse('2026-12-26T15:59:00.000Z');
    assert.equal(localDay.currentLocalDayKey('Asia/Shanghai', nowUtcMs), '2026-12-26');
    assert.equal(localDay.msUntilNextLocalDay(nowUtcMs, 'Asia/Shanghai'), 60_000);
  });
});

describe('quick date filter application', () => {
  it('applies today, clears undatedOnly and preserves other dimensions', () => {
    const nowUtcMs = shanghaiNoonUtcMs('2026-12-26');
    const inputFilter = createFilter({
      undatedOnly: true,
      startUtc: null,
      endUtc: null
    });
    const actualFilter = localDay.applyQuickDatePreset(inputFilter, 'today', 'Asia/Shanghai', nowUtcMs);
    const expectedRange = localDay.localInclusiveDaysToUtcRange('2026-12-26', '2026-12-26', 'Asia/Shanghai');
    assert.equal(actualFilter.startUtc, expectedRange.startUtc);
    assert.equal(actualFilter.endUtc, expectedRange.endUtc);
    assert.equal(actualFilter.undatedOnly, false);
    assert.equal(actualFilter.agent, 'cursor');
    assert.equal(actualFilter.projectKey, 'demo-project');
    assert.equal(actualFilter.model, 'gpt-test');
    assert.equal(actualFilter.sourceId, 'src-1');
    assert.equal(actualFilter.search, 'session-keep');
    assert.equal(localDay.matchQuickDatePreset(actualFilter, 'Asia/Shanghai', nowUtcMs), 'today');
  });

  it('clears the date range for all without dropping search or project', () => {
    const nowUtcMs = shanghaiNoonUtcMs('2026-12-26');
    const datedFilter = localDay.applyQuickDatePreset(createFilter(), 'last7Days', 'Asia/Shanghai', nowUtcMs);
    const actualFilter = localDay.applyQuickDatePreset(datedFilter, 'all', 'Asia/Shanghai', nowUtcMs);
    assert.equal(actualFilter.startUtc, null);
    assert.equal(actualFilter.endUtc, null);
    assert.equal(actualFilter.undatedOnly, false);
    assert.equal(actualFilter.search, 'session-keep');
    assert.equal(actualFilter.projectKey, 'demo-project');
    assert.equal(localDay.matchQuickDatePreset(actualFilter, 'Asia/Shanghai', nowUtcMs), 'all');
  });

  it('does not treat undatedOnly as the all preset', () => {
    const nowUtcMs = shanghaiNoonUtcMs('2026-12-26');
    const undatedFilter = createFilter({ undatedOnly: true, startUtc: null, endUtc: null });
    assert.equal(localDay.matchQuickDatePreset(undatedFilter, 'Asia/Shanghai', nowUtcMs), null);
  });

  it('prefers the remembered Monday this-week preset over today when ranges collide', () => {
    const mondayNow = shanghaiNoonUtcMs('2026-12-28');
    const weekFilter = localDay.applyQuickDatePreset(createFilter(), 'thisWeek', 'Asia/Shanghai', mondayNow);
    assert.equal(localDay.matchQuickDatePreset(weekFilter, 'Asia/Shanghai', mondayNow), 'thisWeek');
    const todayFilter = localDay.applyQuickDatePreset(createFilter(), 'today', 'Asia/Shanghai', mondayNow);
    assert.equal(localDay.matchQuickDatePreset(todayFilter, 'Asia/Shanghai', mondayNow), 'today');
  });

  it('rolls remembered this-week across local midnight instead of collapsing to today', () => {
    const mondayNow = shanghaiNoonUtcMs('2026-12-28');
    const tuesdayNow = shanghaiNoonUtcMs('2026-12-29');
    const mondayFilter = localDay.applyQuickDatePreset(createFilter(), 'thisWeek', 'Asia/Shanghai', mondayNow);
    const rolledFilter = localDay.rollQuickDatePresetFilter(mondayFilter, mondayNow, tuesdayNow, 'Asia/Shanghai');
    const expectedRange = localDay.localInclusiveDaysToUtcRange('2026-12-28', '2026-12-29', 'Asia/Shanghai');
    assert.equal(rolledFilter.startUtc, expectedRange.startUtc);
    assert.equal(rolledFilter.endUtc, expectedRange.endUtc);
    assert.equal(rolledFilter.search, 'session-keep');
    assert.equal(localDay.matchQuickDatePreset(rolledFilter, 'Asia/Shanghai', tuesdayNow), 'thisWeek');
  });

  it('rolls today and last 7 days after the local date changes', () => {
    const firstNow = shanghaiNoonUtcMs('2026-12-26');
    const nextNow = shanghaiNoonUtcMs('2026-12-27');
    const todayFilter = localDay.applyQuickDatePreset(createFilter(), 'today', 'Asia/Shanghai', firstNow);
    const rolledToday = localDay.rollQuickDatePresetFilter(todayFilter, firstNow, nextNow, 'Asia/Shanghai');
    const expectedToday = localDay.localInclusiveDaysToUtcRange('2026-12-27', '2026-12-27', 'Asia/Shanghai');
    assert.equal(rolledToday.startUtc, expectedToday.startUtc);
    assert.equal(rolledToday.endUtc, expectedToday.endUtc);

    const last7Filter = localDay.applyQuickDatePreset(createFilter(), 'last7Days', 'Asia/Shanghai', firstNow);
    const rolledLast7 = localDay.rollQuickDatePresetFilter(last7Filter, firstNow, nextNow, 'Asia/Shanghai');
    const expectedLast7 = localDay.localInclusiveDaysToUtcRange('2026-12-21', '2026-12-27', 'Asia/Shanghai');
    assert.equal(rolledLast7.startUtc, expectedLast7.startUtc);
    assert.equal(rolledLast7.endUtc, expectedLast7.endUtc);
  });

  it('leaves custom ranges and the all preset unchanged across midnight', () => {
    const firstNow = shanghaiNoonUtcMs('2026-12-26');
    const nextNow = shanghaiNoonUtcMs('2026-12-27');
    const customRange = localDay.localInclusiveDaysToUtcRange('2026-12-10', '2026-12-12', 'Asia/Shanghai');
    localDay.rememberQuickDatePreset(null);
    const customFilter = createFilter({
      startUtc: customRange.startUtc,
      endUtc: customRange.endUtc
    });
    const rolledCustom = localDay.rollQuickDatePresetFilter(customFilter, firstNow, nextNow, 'Asia/Shanghai');
    assert.equal(rolledCustom.startUtc, customRange.startUtc);
    assert.equal(rolledCustom.endUtc, customRange.endUtc);

    const allFilter = localDay.applyQuickDatePreset(createFilter(), 'all', 'Asia/Shanghai', firstNow);
    const rolledAll = localDay.rollQuickDatePresetFilter(allFilter, firstNow, nextNow, 'Asia/Shanghai');
    assert.equal(rolledAll.startUtc, null);
    assert.equal(rolledAll.endUtc, null);
  });

  it('keeps manually selected today and yesterday unchanged across local midnight', () => {
    const firstNow = shanghaiNoonUtcMs('2026-12-26');
    const nextNow = shanghaiNoonUtcMs('2026-12-27');
    localDay.rememberQuickDatePreset(null);

    const todayRange = localDay.localInclusiveDaysToUtcRange('2026-12-26', '2026-12-26', 'Asia/Shanghai');
    const manualTodayFilter = createFilter({
      startUtc: todayRange.startUtc,
      endUtc: todayRange.endUtc
    });
    const rolledManualToday = localDay.rollQuickDatePresetFilter(
      manualTodayFilter,
      firstNow,
      nextNow,
      'Asia/Shanghai'
    );
    assert.equal(rolledManualToday.startUtc, todayRange.startUtc);
    assert.equal(rolledManualToday.endUtc, todayRange.endUtc);

    const yesterdayRange = localDay.localInclusiveDaysToUtcRange('2026-12-25', '2026-12-25', 'Asia/Shanghai');
    const manualYesterdayFilter = createFilter({
      startUtc: yesterdayRange.startUtc,
      endUtc: yesterdayRange.endUtc
    });
    const rolledManualYesterday = localDay.rollQuickDatePresetFilter(
      manualYesterdayFilter,
      firstNow,
      nextNow,
      'Asia/Shanghai'
    );
    assert.equal(rolledManualYesterday.startUtc, yesterdayRange.startUtc);
    assert.equal(rolledManualYesterday.endUtc, yesterdayRange.endUtc);
  });

  it('does not roll after a manual click on the same day as today', () => {
    const firstNow = shanghaiNoonUtcMs('2026-12-26');
    const nextNow = shanghaiNoonUtcMs('2026-12-27');
    const todayFilter = localDay.applyQuickDatePreset(createFilter(), 'today', 'Asia/Shanghai', firstNow);
    const expectedClickedToday = localDay.localInclusiveDaysToUtcRange('2026-12-26', '2026-12-26', 'Asia/Shanghai');

    localDay.rememberQuickDatePreset(null);
    const clickRange = localDay.localDayClickToUtcRange('2026-12-26', 'Asia/Shanghai');
    const clickedTodayFilter = {
      ...todayFilter,
      startUtc: clickRange.startUtc,
      endUtc: clickRange.endUtc,
      timezone: clickRange.timezone,
      undatedOnly: false
    };
    const rolledClickedToday = localDay.rollQuickDatePresetFilter(
      clickedTodayFilter,
      firstNow,
      nextNow,
      'Asia/Shanghai'
    );
    assert.equal(rolledClickedToday.startUtc, expectedClickedToday.startUtc);
    assert.equal(rolledClickedToday.endUtc, expectedClickedToday.endUtc);

    const rolledQuickToday = localDay.rollQuickDatePresetFilter(
      localDay.applyQuickDatePreset(createFilter(), 'today', 'Asia/Shanghai', firstNow),
      firstNow,
      nextNow,
      'Asia/Shanghai'
    );
    const expectedQuickToday = localDay.localInclusiveDaysToUtcRange('2026-12-27', '2026-12-27', 'Asia/Shanghai');
    assert.equal(rolledQuickToday.startUtc, expectedQuickToday.startUtc);
    assert.equal(rolledQuickToday.endUtc, expectedQuickToday.endUtc);
  });
});

describe('overview date click contract', () => {
  it('clears the remembered quick date preset before applying a clicked day', () => {
    const dashboardSource = readFileSync(join(SRC_DIR, 'renderer/components/OverviewDashboard.tsx'), 'utf8');
    const overviewPageSource = readFileSync(join(SRC_DIR, 'renderer/pages/OverviewPage.tsx'), 'utf8');
    assert.match(dashboardSource, /rememberQuickDatePreset\(null\)/);
    assert.match(overviewPageSource, /rememberQuickDatePreset\(null\)/);
  });
});

describe('quick date filter bar contract', () => {
  it('exposes wrapping快捷日期 chips for every FilterBar', () => {
    const filterBarSource = readFileSync(join(SRC_DIR, 'renderer/components/FilterBar.tsx'), 'utf8');
    const styleSource = readFileSync(join(SRC_DIR, 'renderer/components/filterBarQuickDates.css'), 'utf8');
    assert.deepEqual(
      localDay.QUICK_DATE_PRESET_IDS.map((preset) => localDay.QUICK_DATE_PRESET_LABELS[preset]),
      ['今天', '昨天', '本周（周一）', '本月', '近7天', '近30天', '全部']
    );
    assert.match(filterBarSource, /QUICK_DATE_PRESET_IDS/);
    assert.match(filterBarSource, /QUICK_DATE_PRESET_LABELS/);
    assert.match(filterBarSource, /applyQuickDatePreset/);
    assert.match(filterBarSource, /rememberQuickDatePreset\(null\)/);
    assert.match(styleSource, /flex-wrap:\s*wrap/);
    assert.match(styleSource, /\.filter-quick-date\.is-selected/);
  });
});
