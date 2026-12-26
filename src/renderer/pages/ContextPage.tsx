import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import type * as echarts from 'echarts';
import { formatBytes, formatLocalTime, formatMetric, formatNumber } from '../../shared/format';
import { withQueryTimezone } from '../../shared/queryFilter';
import type {
  ContextComparisonResponse,
  QueryFilter,
  SessionListItem,
  SessionTimelineResponse
} from '../../shared/types';
import { getBridge } from '../api/client';
import { QualityBadge } from '../components/Badge';
import { ComparableRequestPicker } from '../components/ComparableRequestPicker';
import { EChartBox } from '../components/EChartBox';

const INTERMEDIATE_PAGE_SIZE = 100;
const LONG_SESSION_EVENT_THRESHOLD = 5000;
const LONG_SESSION_COMPARABLE_THRESHOLD = 500;

function countTimelineEvents(timeline: SessionTimelineResponse): number {
  if (typeof timeline.eventCount === 'number') {
    return timeline.eventCount;
  }
  if (timeline.pagination) {
    return timeline.pagination.totalEvents;
  }
  let total = timeline.unassignedEvents.length;
  for (let i = 0; i < timeline.turns.length; i++) {
    total += timeline.turns[i].events.length;
  }
  return total;
}

function countComparableRequests(timeline: SessionTimelineResponse): number {
  if (typeof timeline.comparableRequestCount === 'number') {
    return timeline.comparableRequestCount;
  }
  return timeline.comparableRequests.length;
}

function isLongSessionTimeline(timeline: SessionTimelineResponse): boolean {
  return (
    countTimelineEvents(timeline) >= LONG_SESSION_EVENT_THRESHOLD ||
    countComparableRequests(timeline) >= LONG_SESSION_COMPARABLE_THRESHOLD
  );
}

interface ContextPageProps {
  filter: QueryFilter;
  initialSessionId: string | null;
  onJumpEvidence: (eventId: string) => void;
  refreshTick: number;
}

export const ContextPage: React.FC<ContextPageProps> = ({
  filter,
  initialSessionId,
  onJumpEvidence,
  refreshTick
}) => {
  const [sessions, setSessions] = useState<SessionListItem[]>([]);
  const [selectedSessionId, setSelectedSessionId] = useState<string | null>(initialSessionId);
  const [timeline, setTimeline] = useState<SessionTimelineResponse | null>(null);
  const [loadingTimeline, setLoadingTimeline] = useState(false);
  const [refreshingTimeline, setRefreshingTimeline] = useState(false);
  const [timelineError, setTimelineError] = useState<string | null>(null);
  const [hasPendingUpdate, setHasPendingUpdate] = useState(false);
  const [snapshotLoadedAtUtc, setSnapshotLoadedAtUtc] = useState<string | null>(null);
  const [fromEventId, setFromEventId] = useState<string>('');
  const [toEventId, setToEventId] = useState<string>('');
  const [comparison, setComparison] = useState<ContextComparisonResponse | null>(null);
  const [loadingComparison, setLoadingComparison] = useState(false);
  const [comparisonError, setComparisonError] = useState<string | null>(null);
  const [compareRefreshNonce, setCompareRefreshNonce] = useState(0);
  const [intermediatePage, setIntermediatePage] = useState<number>(1);
  const [intermediatePageInput, setIntermediatePageInput] = useState<string>('1');

  const mountedRef = useRef(true);
  const filterKey = useMemo(() => JSON.stringify(filter), [filter]);
  const filterRef = useRef(filter);
  filterRef.current = filter;

  const activeSessionIdRef = useRef<string | null>(selectedSessionId);
  activeSessionIdRef.current = selectedSessionId;
  const timelineRef = useRef<SessionTimelineResponse | null>(timeline);
  timelineRef.current = timeline;
  const fromEventIdRef = useRef<string>(fromEventId);
  fromEventIdRef.current = fromEventId;
  const toEventIdRef = useRef<string>(toEventId);
  toEventIdRef.current = toEventId;
  const comparisonRef = useRef<ContextComparisonResponse | null>(comparison);
  comparisonRef.current = comparison;

  const sessionsReqSeqRef = useRef(0);
  const sessionsInFlightRef = useRef<{ filterKey: string; seq: number } | null>(null);
  const sessionsPendingRefreshRef = useRef(false);

  const timelineReqSeqRef = useRef(0);
  const timelineInFlightRef = useRef<{ sessionId: string; seq: number } | null>(null);
  const timelinePendingAutoRef = useRef(false);
  const timelinePendingManualRef = useRef(false);

  const compareReqSeqRef = useRef(0);
  const compareInFlightRef = useRef<{ key: string; seq: number } | null>(null);
  const comparePendingRefreshRef = useRef(false);

  const prevRefreshTickRef = useRef(refreshTick);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    if (initialSessionId) setSelectedSessionId(initialSessionId);
  }, [initialSessionId]);

  const loadSessions = useCallback((targetFilterKey: string) => {
    const inFlight = sessionsInFlightRef.current;
    if (inFlight && inFlight.filterKey === targetFilterKey) {
      sessionsPendingRefreshRef.current = true;
      return;
    }

    const requestSeq = ++sessionsReqSeqRef.current;
    sessionsInFlightRef.current = { filterKey: targetFilterKey, seq: requestSeq };
    sessionsPendingRefreshRef.current = false;

    getBridge()
      .listSessions({ filter: withQueryTimezone(filterRef.current), sortBy: 'known_usage', sortDir: 'desc', limit: 100 })
      .then((res) => {
        if (!mountedRef.current || sessionsReqSeqRef.current !== requestSeq) return;
        setSessions(res.items);
        if (res.items.length > 0) {
          setSelectedSessionId((prev) => prev ?? res.items[0].id);
        }
      })
      .catch(() => {})
      .finally(() => {
        if (sessionsInFlightRef.current?.seq === requestSeq) {
          sessionsInFlightRef.current = null;
        }
        if (
          mountedRef.current &&
          sessionsReqSeqRef.current === requestSeq &&
          sessionsPendingRefreshRef.current
        ) {
          sessionsPendingRefreshRef.current = false;
          loadSessions(targetFilterKey);
        }
      });
  }, []);

  useEffect(() => {
    loadSessions(filterKey);
  }, [filterKey, refreshTick, loadSessions]);

  const loadTimeline = useCallback(
    (sessionId: string, options: { manual: boolean; isInitial: boolean }) => {
      const inFlight = timelineInFlightRef.current;
      if (inFlight && inFlight.sessionId === sessionId) {
        if (options.manual) {
          timelinePendingManualRef.current = true;
        } else {
          timelinePendingAutoRef.current = true;
        }
        return;
      }

      const requestSeq = ++timelineReqSeqRef.current;
      timelineInFlightRef.current = { sessionId, seq: requestSeq };
      timelinePendingAutoRef.current = false;
      timelinePendingManualRef.current = false;

      const hasCurrentTimeline =
        !options.isInitial &&
        timelineRef.current !== null &&
        timelineRef.current.session.id === sessionId;

      if (hasCurrentTimeline) {
        setRefreshingTimeline(true);
      } else {
        setLoadingTimeline(true);
      }
      setTimelineError(null);

      getBridge()
        .getSessionTimeline(sessionId, { comparableRequestsOnly: true })
        .then((tl) => {
          if (!mountedRef.current) return;
          if (timelineReqSeqRef.current !== requestSeq || activeSessionIdRef.current !== sessionId) {
            return;
          }

          timelineRef.current = tl;
          setTimeline(tl);
          setSnapshotLoadedAtUtc(new Date().toISOString());
          setTimelineError(null);

          const reqs = tl.comparableRequests;
          if (reqs.length >= 2) {
            const currentFrom = fromEventIdRef.current;
            const currentTo = toEventIdRef.current;
            const hasFrom = currentFrom !== '' && reqs.some((r) => r.eventId === currentFrom);
            const hasTo = currentTo !== '' && reqs.some((r) => r.eventId === currentTo);

            const nextFrom = hasFrom ? currentFrom : reqs[0].eventId;
            let nextTo = hasTo ? currentTo : reqs[1].eventId;
            if (!hasTo && nextTo === nextFrom) {
              nextTo = nextFrom === reqs[0].eventId ? reqs[1].eventId : reqs[reqs.length - 1].eventId;
            }

            if (nextFrom !== currentFrom) {
              fromEventIdRef.current = nextFrom;
              setFromEventId(nextFrom);
            }
            if (nextTo !== currentTo) {
              toEventIdRef.current = nextTo;
              setToEventId(nextTo);
            }
            if (options.manual && nextFrom === currentFrom && nextTo === currentTo) {
              setCompareRefreshNonce((n) => n + 1);
            }
          } else {
            fromEventIdRef.current = '';
            toEventIdRef.current = '';
            setFromEventId('');
            setToEventId('');
            setComparison(null);
          }

          const isLong = isLongSessionTimeline(tl);
          const pendingManual = timelinePendingManualRef.current;
          const pendingAuto = timelinePendingAutoRef.current;
          timelinePendingManualRef.current = false;
          timelinePendingAutoRef.current = false;

          if (timelineInFlightRef.current?.seq === requestSeq) {
            timelineInFlightRef.current = null;
          }
          setLoadingTimeline(false);
          setRefreshingTimeline(false);

          if (pendingManual) {
            loadTimeline(sessionId, { manual: true, isInitial: false });
          } else if (pendingAuto) {
            if (isLong) {
              setHasPendingUpdate(true);
            } else {
              setHasPendingUpdate(false);
              loadTimeline(sessionId, { manual: false, isInitial: false });
            }
          } else {
            setHasPendingUpdate(false);
          }
        })
        .catch(() => {
          if (!mountedRef.current) return;
          if (timelineReqSeqRef.current !== requestSeq || activeSessionIdRef.current !== sessionId) {
            return;
          }
          if (timelineInFlightRef.current?.seq === requestSeq) {
            timelineInFlightRef.current = null;
          }
          setLoadingTimeline(false);
          setRefreshingTimeline(false);
          if (hasCurrentTimeline) {
            setTimelineError('刷新会话快照失败，当前继续展示已加载快照。');
          } else {
            timelineRef.current = null;
            setTimeline(null);
            setComparison(null);
            setTimelineError('加载会话可比较请求失败，请点击手动刷新重试。');
          }
        });
    },
    []
  );

  // Only reset timeline, A/B selection, comparison, and pagination when switching sessions
  useEffect(() => {
    activeSessionIdRef.current = selectedSessionId;
    timelinePendingAutoRef.current = false;
    timelinePendingManualRef.current = false;
    comparePendingRefreshRef.current = false;

    timelineRef.current = null;
    fromEventIdRef.current = '';
    toEventIdRef.current = '';
    comparisonRef.current = null;

    setTimeline(null);
    setFromEventId('');
    setToEventId('');
    setComparison(null);
    setComparisonError(null);
    setTimelineError(null);
    setHasPendingUpdate(false);
    setSnapshotLoadedAtUtc(null);
    setIntermediatePage(1);
    setIntermediatePageInput('1');
    setRefreshingTimeline(false);
    setLoadingComparison(false);

    if (!selectedSessionId) {
      timelineReqSeqRef.current += 1;
      compareReqSeqRef.current += 1;
      timelineInFlightRef.current = null;
      compareInFlightRef.current = null;
      setLoadingTimeline(false);
      return;
    }

    loadTimeline(selectedSessionId, { manual: false, isInitial: true });
  }, [selectedSessionId, loadTimeline]);

  // Handle background auto-refresh ticks without clearing timeline or resetting A/B / pagination
  useEffect(() => {
    if (prevRefreshTickRef.current === refreshTick) return;
    prevRefreshTickRef.current = refreshTick;

    const sid = activeSessionIdRef.current;
    if (!sid) return;

    const currentTl = timelineRef.current;
    if (currentTl && currentTl.session.id === sid && isLongSessionTimeline(currentTl)) {
      setHasPendingUpdate(true);
      return;
    }

    loadTimeline(sid, { manual: false, isInitial: false });
  }, [refreshTick, loadTimeline]);

  const runComparison = useCallback((sessionId: string, fromId: string, toId: string) => {
    const compareKey = `${sessionId}::${fromId}::${toId}`;
    const inFlight = compareInFlightRef.current;
    if (inFlight && inFlight.key === compareKey) {
      comparePendingRefreshRef.current = true;
      return;
    }

    const requestSeq = ++compareReqSeqRef.current;
    compareInFlightRef.current = { key: compareKey, seq: requestSeq };
    comparePendingRefreshRef.current = false;
    setLoadingComparison(true);
    setComparisonError(null);

    getBridge()
      .compareContext({ sessionId, fromEventId: fromId, toEventId: toId })
      .then((res) => {
        if (!mountedRef.current) return;
        if (
          compareReqSeqRef.current !== requestSeq ||
          activeSessionIdRef.current !== sessionId ||
          fromEventIdRef.current !== fromId ||
          toEventIdRef.current !== toId
        ) {
          return;
        }
        comparisonRef.current = res;
        setComparison(res);
        setComparisonError(null);
      })
      .catch(() => {
        if (!mountedRef.current) return;
        if (
          compareReqSeqRef.current !== requestSeq ||
          activeSessionIdRef.current !== sessionId ||
          fromEventIdRef.current !== fromId ||
          toEventIdRef.current !== toId
        ) {
          return;
        }
        const existing = comparisonRef.current;
        const isSamePair =
          existing !== null &&
          existing.sessionId === sessionId &&
          existing.fromEventId === fromId &&
          existing.toEventId === toId;
        if (!isSamePair) {
          comparisonRef.current = null;
          setComparison(null);
        }
        setComparisonError('计算上下文区间变化失败，请重试或刷新快照。');
      })
      .finally(() => {
        if (compareInFlightRef.current?.seq === requestSeq) {
          compareInFlightRef.current = null;
        }
        if (
          mountedRef.current &&
          compareReqSeqRef.current === requestSeq &&
          activeSessionIdRef.current === sessionId &&
          fromEventIdRef.current === fromId &&
          toEventIdRef.current === toId
        ) {
          setLoadingComparison(false);
          if (comparePendingRefreshRef.current) {
            comparePendingRefreshRef.current = false;
            runComparison(sessionId, fromId, toId);
          }
        }
      });
  }, []);

  useEffect(() => {
    if (!selectedSessionId || !fromEventId || !toEventId) {
      compareReqSeqRef.current += 1;
      compareInFlightRef.current = null;
      comparePendingRefreshRef.current = false;
      setLoadingComparison(false);
      return;
    }
    runComparison(selectedSessionId, fromEventId, toEventId);
  }, [selectedSessionId, fromEventId, toEventId, compareRefreshNonce, runComparison]);

  // Reset intermediate event pagination only when switching session or A/B pair
  useEffect(() => {
    setIntermediatePage(1);
    setIntermediatePageInput('1');
  }, [selectedSessionId, fromEventId, toEventId]);

  const activeTimeline =
    timeline && selectedSessionId && timeline.session.id === selectedSessionId ? timeline : null;
  const timelineEventCount = useMemo(
    () => (activeTimeline ? countTimelineEvents(activeTimeline) : 0),
    [activeTimeline]
  );
  const isLongSession = useMemo(
    () => (activeTimeline ? isLongSessionTimeline(activeTimeline) : false),
    [activeTimeline]
  );

  const intermediateTotal = comparison ? comparison.intermediateEvents.length : 0;
  const intermediateTotalPages = Math.max(1, Math.ceil(intermediateTotal / INTERMEDIATE_PAGE_SIZE));
  const safeIntermediatePage = Math.min(Math.max(1, intermediatePage), intermediateTotalPages);
  const intermediateStart = (safeIntermediatePage - 1) * INTERMEDIATE_PAGE_SIZE;
  const intermediateEnd = Math.min(intermediateTotal, intermediateStart + INTERMEDIATE_PAGE_SIZE);
  const visibleIntermediateEvents = useMemo(
    () => (comparison ? comparison.intermediateEvents.slice(intermediateStart, intermediateEnd) : []),
    [comparison, intermediateStart, intermediateEnd]
  );

  useEffect(() => {
    if (intermediatePage > intermediateTotalPages) {
      setIntermediatePage(intermediateTotalPages);
      setIntermediatePageInput(String(intermediateTotalPages));
    }
  }, [intermediatePage, intermediateTotalPages]);

  const goToIntermediatePage = (target: number) => {
    const clamped = Math.min(Math.max(1, Math.trunc(target)), intermediateTotalPages);
    setIntermediatePage(clamped);
    setIntermediatePageInput(String(clamped));
  };

  const hasSelectedInList = selectedSessionId ? sessions.some((s) => s.id === selectedSessionId) : false;

  const waterfallOption = useMemo<echarts.EChartsOption>(() => {
    if (!comparison || !comparison.comparable || comparison.netDeltaReference.value === null) return {};
    const names = [...comparison.categories.map((c) => c.label), '未归因残差'];
    const values = [
      ...comparison.categories.map((c) => c.deltaTokenEstimate ?? 0),
      comparison.unattributedResidual.value ?? 0
    ];
    return {
      tooltip: { trigger: 'axis', axisPointer: { type: 'shadow' } },
      grid: { left: 56, right: 20, top: 20, bottom: 48 },
      xAxis: { type: 'category', data: names, axisLabel: { color: '#475569', fontSize: 11, rotate: 12 } },
      yAxis: { type: 'value', name: '估算 Token 变化 (≈)', splitLine: { lineStyle: { color: '#eef2f7' } } },
      series: [
        {
          type: 'bar',
          barMaxWidth: 36,
          data: values.map((v, idx) => ({
            value: v,
            itemStyle: {
              color: idx === values.length - 1 ? '#94a3b8' : v >= 0 ? '#2563eb' : '#ef4444',
              borderRadius: [4, 4, 0, 0]
            }
          }))
        }
      ]
    };
  }, [comparison]);

  return (
    <div className="stack">
      <div className="card">
        <div className="card-header">
          <div>
            <h3 className="card-title">同会话上下文双点对比</h3>
            <div className="card-subtitle">
              公式参考：净变化参考值 = 本次输入 − 上次输入 − 上次输出；跨压缩/换模型/负值边界自动停止简单归因
            </div>
          </div>
        </div>

        <div style={{ display: 'flex', flexWrap: 'wrap', gap: 12, alignItems: 'center' }}>
          <label className="filter-group">
            <span>选择会话</span>
            <select
              className="select"
              style={{ minWidth: 260 }}
              value={selectedSessionId || ''}
              onChange={(e) => setSelectedSessionId(e.target.value || null)}
            >
              {sessions.length === 0 && !activeTimeline && <option value="">暂无可用会话</option>}
              {selectedSessionId && !hasSelectedInList && activeTimeline && (
                <option value={activeTimeline.session.id}>
                  [{activeTimeline.session.agent}] {activeTimeline.session.externalId.slice(0, 22)} · 请求{' '}
                  {formatNumber(activeTimeline.session.confirmedRequests)}
                </option>
              )}
              {sessions.map((s) => (
                <option key={s.id} value={s.id}>
                  [{s.agent}] {s.externalId.slice(0, 22)} · 请求 {formatNumber(s.confirmedRequests)}
                </option>
              ))}
            </select>
          </label>

          {selectedSessionId && (
            <button
              className={`btn btn-sm ${hasPendingUpdate ? 'btn-primary' : ''}`}
              disabled={loadingTimeline || refreshingTimeline}
              onClick={() =>
                loadTimeline(selectedSessionId, {
                  manual: true,
                  isInitial: !activeTimeline
                })
              }
            >
              {refreshingTimeline
                ? '正在刷新快照...'
                : isLongSession
                  ? hasPendingUpdate
                    ? '刷新快照（有新数据）'
                    : '刷新快照'
                  : '手动刷新'}
            </button>
          )}

          {loadingTimeline && !activeTimeline && (
            <span style={{ fontSize: 12, color: 'var(--text-muted)' }}>正在加载会话可比较请求...</span>
          )}

          {activeTimeline && !isLongSession && refreshingTimeline && (
            <span style={{ fontSize: 12, color: 'var(--text-muted)' }}>
              正在同步最新请求（保留已选 A/B 与页码）...
            </span>
          )}
        </div>

        {activeTimeline && isLongSession && (
          <div
            className={`notice ${hasPendingUpdate ? 'notice-warn' : 'notice-info'}`}
            style={{ marginTop: 10, padding: '8px 12px', fontSize: 12 }}
          >
            <div style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: 8 }}>
              <span className={`badge ${hasPendingUpdate ? 'badge-warn' : 'badge-info'}`}>长会话快照模式</span>
              <span className="num">
                当前快照含 {formatNumber(timelineEventCount)} 条事件、
                {formatNumber(activeTimeline.comparableRequests.length)} 条可比较请求
                {snapshotLoadedAtUtc ? `（加载于 ${formatLocalTime(snapshotLoadedAtUtc).slice(11)}）` : ''}。
                {hasPendingUpdate
                  ? '后台采集有新事件，已暂停自动重载以免打断操作；点击「刷新快照」手动同步（保留已选 A/B 与页码）。'
                  : '已暂停自动重载以避免采集刷新重置已选 A/B 与翻页，可随时点击「刷新快照」手动同步。'}
              </span>
            </div>
          </div>
        )}

        {timelineError && (
          <div className="notice notice-warn" style={{ marginTop: 10, padding: '8px 12px', fontSize: 12 }}>
            {timelineError}
          </div>
        )}

        {activeTimeline && selectedSessionId && activeTimeline.comparableRequests.length >= 2 && (
          <ComparableRequestPicker
            sessionId={selectedSessionId}
            requests={activeTimeline.comparableRequests}
            fromEventId={fromEventId}
            toEventId={toEventId}
            onChangeFrom={(evId) => setFromEventId(evId)}
            onChangeTo={(evId) => setToEventId(evId)}
            onChangePair={(nextFrom, nextTo) => {
              setFromEventId(nextFrom);
              setToEventId(nextTo);
            }}
          />
        )}
      </div>

      {!loadingTimeline && activeTimeline && activeTimeline.comparableRequests.length < 2 && (
        <div className="notice notice-info">
          当前会话不足 2 次带计量记录的请求，无法执行双点输入差值比较。您仍可在「会话与时间线」查看逐条事件增量。
        </div>
      )}

      {comparisonError && (
        <div className="notice notice-warn" style={{ fontSize: 12.5 }}>
          {comparisonError}
        </div>
      )}

      {loadingComparison && !comparison && <div className="empty-state">正在计算上下文区间变化...</div>}

      {comparison && (
        <>
          {loadingComparison && (
            <div className="notice notice-info" style={{ padding: '7px 12px', fontSize: 12 }}>
              正在重新计算上下文区间变化（当前先保留上一次结果）...
            </div>
          )}
          {!comparison.comparable && (
            <div className="notice notice-warn">
              <div>
                <strong>已切换为「事件增量视图」（停止简单归因并隐藏占比图）：</strong>
                <ul style={{ margin: '4px 0 0 18px', padding: 0 }}>
                  {comparison.incomparableReasons.map((r, i) => (
                    <li key={i}>{r}</li>
                  ))}
                </ul>
              </div>
            </div>
          )}

          {comparison.estimationExceedsInput && (
            <div className="notice notice-warn">
              本地估算增量 ({formatNumber(comparison.observedEstimateTotalDelta, 'estimated')}) 高于源端净变化参考值 (
              {formatMetric(comparison.netDeltaReference)})，已直接报告偏差而不强行缩放填满占比图。
            </div>
          )}

          <div className="kpi-grid">
            <div className="kpi-card">
              <div className="kpi-top">
                <span className="kpi-label">起点输入 A</span>
                <QualityBadge quality={comparison.fromInput.quality} />
              </div>
              <div className="kpi-value num">{formatMetric(comparison.fromInput)}</div>
              <div className="kpi-foot">模型：{comparison.fromModel || '未知'}</div>
            </div>
            <div className="kpi-card">
              <div className="kpi-top">
                <span className="kpi-label">起点输出 A</span>
                <QualityBadge quality={comparison.fromOutput.quality} />
              </div>
              <div className="kpi-value num">{formatMetric(comparison.fromOutput)}</div>
              <div className="kpi-foot">用于计算参考差值</div>
            </div>
            <div className="kpi-card">
              <div className="kpi-top">
                <span className="kpi-label">终点输入 B</span>
                <QualityBadge quality={comparison.toInput.quality} />
              </div>
              <div className="kpi-value num">{formatMetric(comparison.toInput)}</div>
              <div className="kpi-foot">模型：{comparison.toModel || '未知'}</div>
            </div>
            <div className="kpi-card">
              <div className="kpi-top">
                <span className="kpi-label">净变化参考值</span>
                <QualityBadge quality={comparison.netDeltaReference.quality} />
              </div>
              <div className="kpi-value num">{formatMetric(comparison.netDeltaReference)}</div>
              <div className="kpi-foot">{comparison.comparable ? '同区间参考值（非单一工具精确归因）' : '跨边界不可直接解释'}</div>
            </div>
          </div>

          <div className="card" style={{ padding: '10px 14px', fontSize: 12.5, color: 'var(--text-secondary)' }}>
            <div>{comparison.formulaText}</div>
            <div style={{ marginTop: 4, fontSize: 11.5, color: 'var(--text-muted)' }}>
              估算方法：{comparison.estimationMethod}
            </div>
          </div>

          {comparison.comparable && Object.keys(waterfallOption).length > 0 && (
            <div className="card">
              <div className="card-header">
                <div>
                  <h3 className="card-title">区间可观测增量与未归因残差</h3>
                  <div className="card-subtitle">估算值均带「≈」标记，不覆盖源端报告总量</div>
                </div>
              </div>
              <EChartBox option={waterfallOption} height={250} />
            </div>
          )}

          <div className="grid-2">
            <div className="card">
              <div className="card-header">
                <div>
                  <h3 className="card-title">分类增量明细</h3>
                  <div className="card-subtitle">点击查看该分类对应的有源定位事件</div>
                </div>
              </div>
              {comparison.categories.length === 0 ? (
                <div className="empty-state">区间内未观察到带文本长度的内容片段</div>
              ) : (
                <div className="table-wrap">
                  <table className="data-table">
                    <thead>
                      <tr>
                        <th>内容分类</th>
                        <th className="right">新增字节</th>
                        <th className="right">估算 Token</th>
                        <th className="right">证据</th>
                      </tr>
                    </thead>
                    <tbody>
                      {comparison.categories.map((c) => (
                        <tr key={c.category}>
                          <td>
                            <span style={{ fontWeight: 600 }}>{c.label}</span>
                            {c.truncated && <span className="badge badge-warn" style={{ marginLeft: 6 }}>截断</span>}
                          </td>
                          <td className="right num">{formatBytes(c.deltaBytes)}</td>
                          <td className="right num">
                            {c.deltaTokenEstimate !== null ? formatNumber(c.deltaTokenEstimate, 'estimated') : '—'}
                          </td>
                          <td className="right">
                            {c.evidenceEventIds[0] && (
                              <button className="btn btn-sm" onClick={() => onJumpEvidence(c.evidenceEventIds[0])}>
                                定位证据 ({c.evidenceEventIds.length})
                              </button>
                            )}
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              )}
            </div>

            <div className="card">
              <div className="card-header">
                <div>
                  <h3 className="card-title">区间中间事件列表 ({formatNumber(intermediateTotal)})</h3>
                  <div className="card-subtitle">
                    完整展示两次响应之间发生的消息、压缩与工具输出
                    {intermediateTotal > INTERMEDIATE_PAGE_SIZE
                      ? `（每页 ${INTERMEDIATE_PAGE_SIZE} 条，当前第 ${formatNumber(intermediateStart + 1)}–${formatNumber(intermediateEnd)} 条）`
                      : ''}
                  </div>
                </div>
              </div>
              {intermediateTotal === 0 ? (
                <div className="empty-state">区间内无中间事件</div>
              ) : (
                <>
                  <div className="table-wrap">
                    <table className="data-table">
                      <thead>
                        <tr>
                          <th>类型</th>
                          <th>摘要</th>
                          <th className="right">字节</th>
                          <th className="right">操作</th>
                        </tr>
                      </thead>
                      <tbody>
                        {visibleIntermediateEvents.map((ie) => (
                          <tr key={ie.eventId}>
                            <td>
                              <span className={`badge ${ie.kind === 'compaction' ? 'badge-warn' : 'badge-muted'}`}>
                                {ie.kind}
                              </span>
                            </td>
                            <td style={{ fontSize: 12 }}>
                              {ie.summary}
                              {ie.occurredAtUtc && (
                                <div style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                                  {formatLocalTime(ie.occurredAtUtc)}
                                </div>
                              )}
                            </td>
                            <td className="right num">{formatBytes(ie.lengthBytes)}</td>
                            <td className="right">
                              <button className="btn btn-sm" onClick={() => onJumpEvidence(ie.eventId)}>
                                证据
                              </button>
                            </td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>

                  {intermediateTotalPages > 1 && (
                    <div
                      style={{
                        marginTop: 10,
                        paddingTop: 10,
                        borderTop: '1px solid var(--border)',
                        display: 'flex',
                        justifyContent: 'space-between',
                        alignItems: 'center',
                        flexWrap: 'wrap',
                        gap: 8,
                        fontSize: 12
                      }}
                    >
                      <span className="num" style={{ color: 'var(--text-muted)' }}>
                        第 {formatNumber(safeIntermediatePage)} / {formatNumber(intermediateTotalPages)} 页 · 第{' '}
                        {formatNumber(intermediateStart + 1)}–{formatNumber(intermediateEnd)} /{' '}
                        {formatNumber(intermediateTotal)} 条
                      </span>
                      <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                        <button
                          className="btn btn-sm"
                          disabled={safeIntermediatePage <= 1}
                          onClick={() => goToIntermediatePage(1)}
                        >
                          首页
                        </button>
                        <button
                          className="btn btn-sm"
                          disabled={safeIntermediatePage <= 1}
                          onClick={() => goToIntermediatePage(safeIntermediatePage - 1)}
                        >
                          上一页
                        </button>
                        <input
                          type="number"
                          min={1}
                          max={intermediateTotalPages}
                          className="input num"
                          style={{ width: 64, height: 26, padding: '0 6px', fontSize: 12 }}
                          value={intermediatePageInput}
                          onChange={(e) => setIntermediatePageInput(e.target.value)}
                          onKeyDown={(e) => {
                            if (e.key === 'Enter') {
                              const parsed = Number.parseInt(intermediatePageInput.trim(), 10);
                              if (Number.isFinite(parsed)) goToIntermediatePage(parsed);
                            }
                          }}
                          aria-label="中间事件页码"
                        />
                        <button
                          className="btn btn-sm"
                          onClick={() => {
                            const parsed = Number.parseInt(intermediatePageInput.trim(), 10);
                            if (Number.isFinite(parsed)) goToIntermediatePage(parsed);
                          }}
                        >
                          跳转
                        </button>
                        <button
                          className="btn btn-sm"
                          disabled={safeIntermediatePage >= intermediateTotalPages}
                          onClick={() => goToIntermediatePage(safeIntermediatePage + 1)}
                        >
                          下一页
                        </button>
                        <button
                          className="btn btn-sm"
                          disabled={safeIntermediatePage >= intermediateTotalPages}
                          onClick={() => goToIntermediatePage(intermediateTotalPages)}
                        >
                          末页
                        </button>
                      </div>
                    </div>
                  )}
                </>
              )}
            </div>
          </div>
        </>
      )}
    </div>
  );
};
