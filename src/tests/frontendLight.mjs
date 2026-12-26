import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { describe, it } from 'node:test';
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

function expectedOffsetDayStartIso(dayKey, offsetHours) {
  const sign = offsetHours >= 0 ? '+' : '-';
  const absolute = Math.abs(offsetHours);
  const hh = String(Math.floor(absolute)).padStart(2, '0');
  return new Date(`${dayKey}T00:00:00${sign}${hh}:00`).toISOString();
}

const localDay = await importTsModule('shared/localDay.ts');
const overviewGate = await importTsModule('shared/overviewQueryGate.ts');
const tokenFormat = await importTsModule('shared/formatTokenAmount.ts');

describe('local natural day timezone conversion', () => {
  it('maps Asia/Shanghai single day to local midnight exclusive next midnight in UTC', () => {
    const range = localDay.localInclusiveDaysToUtcRange('2026-12-22', '2026-12-22', 'Asia/Shanghai');
    assert.equal(range.startUtc, '2026-12-21T16:00:00.000Z');
    assert.equal(range.endUtc, '2026-12-22T16:00:00.000Z');
    assert.equal(range.timezone, 'Asia/Shanghai');
    assert.notEqual(range.startUtc.slice(0, 10), '2026-12-22');
  });

  it('round-trips control display without UTC slice drift', () => {
    const range = localDay.localInclusiveDaysToUtcRange('2026-12-22', '2026-12-23', 'Asia/Shanghai');
    const inputs = localDay.utcRangeToLocalDayInputs(range.startUtc, range.endUtc, 'Asia/Shanghai');
    assert.equal(inputs.startDay, '2026-12-22');
    assert.equal(inputs.endDay, '2026-12-23');
    assert.equal(range.startUtc.slice(0, 10), '2026-12-21');
    assert.equal(range.endUtc.slice(0, 10), '2026-12-23');
  });

  it('handles America/New_York spring-forward 23-hour local day', () => {
    const range = localDay.localDayClickToUtcRange('2026-03-08', 'America/New_York');
    assert.equal(range.startUtc, '2026-03-08T05:00:00.000Z');
    assert.equal(range.endUtc, '2026-03-09T04:00:00.000Z');
    const durationHours = (Date.parse(range.endUtc) - Date.parse(range.startUtc)) / 3_600_000;
    assert.equal(durationHours, 23);
    const inputs = localDay.utcRangeToLocalDayInputs(range.startUtc, range.endUtc, 'America/New_York');
    assert.equal(inputs.startDay, '2026-03-08');
    assert.equal(inputs.endDay, '2026-03-08');
  });

  it('handles America/New_York fall-back 25-hour local day', () => {
    const range = localDay.localDayClickToUtcRange('2026-11-01', 'America/New_York');
    assert.equal(range.startUtc, '2026-11-01T04:00:00.000Z');
    assert.equal(range.endUtc, '2026-11-02T05:00:00.000Z');
    const durationHours = (Date.parse(range.endUtc) - Date.parse(range.startUtc)) / 3_600_000;
    assert.equal(durationHours, 25);
  });

  it('keeps overview click range identical to filter bar local day range', () => {
    const clickRange = localDay.localDayClickToUtcRange('2026-12-22', 'Asia/Shanghai');
    const filterRange = localDay.localInclusiveDaysToUtcRange('2026-12-22', '2026-12-22', 'Asia/Shanghai');
    assert.deepEqual(clickRange, filterRange);
    assert.equal(clickRange.startUtc, expectedOffsetDayStartIso('2026-12-22', 8));
  });
});

describe('fast overview filter race', () => {
  it('keeps only the latest filter request and hides stale results', async () => {
    const gate = overviewGate.createLatestRequestGate();
    const displayed = [];
    const filters = [
      { agent: 'codex', startUtc: '2026-12-21T16:00:00.000Z' },
      { agent: 'cursor', startUtc: '2026-12-22T16:00:00.000Z' },
      { agent: 'all', startUtc: null }
    ];

    const run = (filter, delayMs) => {
      const requestSeq = gate.next();
      return new Promise((resolve) => {
        setTimeout(() => {
          if (overviewGate.shouldDisplayQueryResult(requestSeq, gate.current())) {
            displayed.push(filter);
          }
          resolve({ requestSeq, filter, accepted: gate.isCurrent(requestSeq) });
        }, delayMs);
      });
    };

    const first = run(filters[0], 40);
    const second = run(filters[1], 20);
    const third = run(filters[2], 5);
    const results = await Promise.all([first, second, third]);

    assert.equal(results[0].accepted, false);
    assert.equal(results[1].accepted, false);
    assert.equal(results[2].accepted, true);
    assert.deepEqual(displayed, [filters[2]]);
    assert.deepEqual(overviewGate.pickLatestFilter(filters), filters[2]);
  });
});

describe('token count units', () => {
  it('keeps missing values unknown and formats 万/亿 units', () => {
    assert.equal(tokenFormat.formatTokenAmount(null), '—');
    assert.equal(tokenFormat.formatTokenAmount(undefined), '—');
    assert.equal(tokenFormat.formatTokenAmount(0), '0');
    assert.equal(tokenFormat.formatTokenAmount(9999), '9,999');
    assert.equal(tokenFormat.formatTokenAmount(10000), '1万');
    assert.equal(tokenFormat.formatTokenAmount(15000), '1.5万');
    assert.match(tokenFormat.formatTokenAmount(100000000), /亿$/);
    assert.notEqual(tokenFormat.formatTokenAmount(null), '0');
  });
});
