import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const SRC_DIR = join(TEST_DIR, '..');
const compiledModules = new Map();

async function loadTypescript() {
  const typescript = await import('typescript').catch(() => null);
  if (!typescript) {
    throw new Error('TYPESCRIPT_REQUIRED');
  }
  return typescript;
}

function resolveTsImport(fromFile, specifier) {
  const resolved = resolve(dirname(fromFile), specifier);
  if (resolved.endsWith('.ts')) {
    return resolved;
  }
  return `${resolved}.ts`;
}

async function compileTsFile(absolutePath) {
  if (compiledModules.has(absolutePath)) {
    return compiledModules.get(absolutePath);
  }
  const pending = (async () => {
    const typescript = await loadTypescript();
    let source = readFileSync(absolutePath, 'utf8');
    const specifiers = Array.from(source.matchAll(/from\s+['"](\.[^'"]+)['"]/g)).map((match) => match[1]);
    for (const specifier of specifiers) {
      const dependencyPath = resolveTsImport(absolutePath, specifier);
      const dependencyUrl = await compileTsFile(dependencyPath);
      source = source.replaceAll(`from '${specifier}'`, `from '${dependencyUrl}'`);
      source = source.replaceAll(`from "${specifier}"`, `from "${dependencyUrl}"`);
    }
    const transpiled = typescript.transpileModule(source, {
      compilerOptions: {
        module: typescript.ModuleKind.ESNext,
        target: typescript.ScriptTarget.ES2022
      },
      fileName: absolutePath
    });
    return `data:text/javascript;base64,${Buffer.from(transpiled.outputText, 'utf8').toString('base64')}`;
  })();
  compiledModules.set(absolutePath, pending);
  return pending;
}

async function importTsModule(relativePath) {
  const absolutePath = join(SRC_DIR, relativePath);
  try {
    return await import(pathToFileURL(absolutePath).href);
  } catch {
    const compiledUrl = await compileTsFile(absolutePath);
    return import(compiledUrl);
  }
}

function day(date, input, output, cacheRead, recordCount = 1) {
  return {
    date,
    input,
    output,
    total: input + output,
    recordCount,
    cacheRead
  };
}

const model = await importTsModule('renderer/overview/dashboardModel.ts');
const localDay = await importTsModule('shared/localDay.ts');

describe('overview dashboard missing dates', () => {
  it('does not treat a missing day as zero', () => {
    const indexed = model.indexDashboardDays([day('2026-12-25', 100, 20, 10)]);
    assert.equal(model.lookupDashboardDay(indexed, '2026-12-26'), null);
    assert.equal(model.totalsFromDay(null).total, null);
    assert.notEqual(model.totalsFromDay(null).total, 0);
  });

  it('keeps an explicit zero day as zero', () => {
    const indexed = model.indexDashboardDays([day('2026-12-26', 0, 0, 0, 0)]);
    const today = model.lookupDashboardDay(indexed, '2026-12-26');
    assert.equal(today.total, 0);
    assert.equal(model.totalsFromDay(today).total, 0);
  });

  it('leaves cache unknown when any present day has null cacheRead', () => {
    const totals = model.sumDashboardDays([
      day('2026-12-25', 10, 2, 4),
      day('2026-12-26', 8, 1, null)
    ]);
    assert.equal(totals.input, 18);
    assert.equal(totals.output, 3);
    assert.equal(totals.total, 21);
    assert.equal(totals.cacheRead, null);
  });
});

describe('overview dashboard fixed periods', () => {
  it('computes today yesterday week and month from calendar days', () => {
    const indexed = model.indexDashboardDays([
      day('2026-12-01', 10, 1, 2),
      day('2026-12-21', 20, 2, 3),
      day('2026-12-25', 30, 3, 4),
      day('2026-12-26', 40, 4, 5)
    ]);
    const summary = model.buildFixedPeriodSummary('2026-12-26', indexed);
    assert.equal(summary.today.totals.total, 44);
    assert.equal(summary.yesterday.totals.total, 33);
    assert.equal(summary.week.totals.total, 20 + 2 + 30 + 3 + 40 + 4);
    assert.equal(summary.month.totals.total, 10 + 1 + 20 + 2 + 30 + 3 + 40 + 4);
    assert.equal(summary.todayChangeDelta, 11);
    assert.equal(summary.todayChangeRatio, 11 / 33);
  });

  it('keeps today unknown when the current day is absent', () => {
    const indexed = model.indexDashboardDays([day('2026-12-25', 30, 3, 4)]);
    const summary = model.buildFixedPeriodSummary('2026-12-26', indexed);
    assert.equal(summary.today.totals.total, null);
    assert.equal(summary.yesterday.totals.total, 33);
    assert.equal(summary.todayChangeDelta, null);
    assert.equal(model.formatChangeRatio(summary.todayChangeRatio, summary.todayChangeDelta), '—');
  });
});

describe('overview dashboard current range', () => {
  it('applies the current local date filter and ignores undated-only', () => {
    const dashboard = {
      today: '2026-12-26',
      days: [day('2026-12-24', 10, 1, 2, 1), day('2026-12-26', 40, 4, 5, 2)],
      rankings: { agent: [], model: [], project: [] },
      excludedAgents: ['cursor']
    };
    const range = localDay.localInclusiveDaysToUtcRange('2026-12-26', '2026-12-26', 'Asia/Shanghai');
    const filtered = model.summarizeCurrentRange(
      dashboard,
      { startUtc: range.startUtc, endUtc: range.endUtc, timezone: 'Asia/Shanghai' },
      'Asia/Shanghai'
    );
    assert.equal(filtered.total, 44);
    assert.equal(filtered.recordCount, 2);
    assert.equal(filtered.cacheRead, 5);

    const undated = model.summarizeCurrentRange(
      dashboard,
      { undatedOnly: true, timezone: 'Asia/Shanghai' },
      'Asia/Shanghai'
    );
    assert.equal(undated.total, null);
    assert.equal(undated.recordCount, null);
  });
});

describe('overview dashboard chart and heatmap', () => {
  it('lists the last 7 and 30 calendar days ending today', () => {
    const last7 = model.listRecentChartDates('2026-12-26', 7);
    const last30 = model.listRecentChartDates('2026-12-26', 30);
    assert.equal(last7.length, 7);
    assert.equal(last7[0], '2026-12-20');
    assert.equal(last7[6], '2026-12-26');
    assert.equal(last30.length, 30);
    assert.equal(last30[0], '2026-11-27');
    assert.equal(last30[29], '2026-12-26');
  });

  it('aligns the year heatmap to real weekdays and keeps missing days empty', () => {
    const indexed = model.indexDashboardDays([day('2026-12-26', 40, 4, 5)]);
    const grid = model.buildYearHeatmapGrid('2026-12-26', indexed);
    assert.equal(grid.endDate, '2026-12-26');
    assert.equal(grid.startDate, '2025-12-27');
    assert.equal(model.weekdayMondayFirst('2026-12-26'), 5);
    const todayCell = grid.weeks
      .flatMap((week) => week.days)
      .find((cell) => cell.date === '2026-12-26' && cell.inRange);
    assert.equal(todayCell.weekdayIndex, 5);
    assert.equal(todayCell.day.total, 44);
    const missingCell = grid.weeks
      .flatMap((week) => week.days)
      .find((cell) => cell.date === '2026-12-25' && cell.inRange);
    assert.equal(missingCell.day, null);
    assert.equal(model.heatmapLevel(null, grid.knownTotals), null);
    const firstMonday = grid.weeks[0].days[0];
    assert.equal(model.weekdayMondayFirst(firstMonday.date), 0);
  });
});

describe('overview dashboard rankings', () => {
  it('computes share, disables unlabeled groups, and toggles linked filters', () => {
    const rows = model.buildRankingRows(
      'agent',
      [
        { key: 'codex', label: 'Codex', total: 80, recordCount: 4 },
        { key: '', label: '', total: 20, recordCount: 1 }
      ],
      { agent: 'all' }
    );
    assert.equal(rows[0].share, 0.8);
    assert.equal(rows[0].canFilter, true);
    assert.equal(rows[1].label, '未标注');
    assert.equal(rows[1].canFilter, false);

    const selected = model.applyRankingFilter({ agent: 'all', model: 'all' }, 'agent', 'codex');
    assert.equal(selected.agent, 'codex');
    const cleared = model.applyRankingFilter(selected, 'agent', 'codex');
    assert.equal(cleared.agent, 'all');
    const blocked = model.applyRankingFilter({ projectKey: 'all' }, 'project', '');
    assert.equal(blocked.projectKey, 'all');
  });
});
