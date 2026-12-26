import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { formatDurationMs, formatLocalTime, formatNumber } from '../../shared/format';
import { withQueryTimezone } from '../../shared/queryFilter';
import type {
  QueryFilter,
  SessionListItem,
  SessionSortField,
  SessionTimelineResponse,
  SortDirection
} from '../../shared/types';
import { getBridge } from '../api/client';
import { AgentBadge, QualityBadge } from '../components/Badge';
import { EvidenceDrawer } from '../components/EvidenceDrawer';
import { FilterBar } from '../components/FilterBar';
import { MAX_TIMELINE_EVENTS_PER_PAGE, SessionTimelineView } from '../components/SessionTimelineView';

const LONG_SESSION_EVENT_THRESHOLD = 5000;
const LONG_SESSION_COMPARABLE_THRESHOLD = 500;
const DEFAULT_TIMELINE_PAGE_SIZE = MAX_TIMELINE_EVENTS_PER_PAGE;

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

interface SessionsPageProps {
  filter: QueryFilter;
  onFilterChange: (next: QueryFilter) => void;
  projects: string[];
  models: string[];
  selectedSessionId: string | null;
  onSelectSession: (sessionId: string | null) => void;
  selectedEventId: string | null;
  onSelectEvent: (eventId: string | null) => void;
  sortBy: SessionSortField;
  sortDir: SortDirection;
  onSortChange: (sortBy: SessionSortField, sortDir: SortDirection) => void;
  onOpenContextCompare: (sessionId: string) => void;
  onExport: (format: 'csv' | 'json') => void;
  refreshTick: number;
}

export const SessionsPage: React.FC<SessionsPageProps> = ({
  filter,
  onFilterChange,
  projects,
  models,
  selectedSessionId,
  onSelectSession,
  selectedEventId,
  onSelectEvent,
  sortBy,
  sortDir,
  onSortChange,
  onOpenContextCompare,
  onExport,
  refreshTick
}) => {
  const [sessions, setSessions] = useState<SessionListItem[]>([]);
  const [totalCount, setTotalCount] = useState(0);
  const [nextCursor, setNextCursor] = useState<string | null>(null);
  const [cursorHistory, setCursorHistory] = useState<Array<string | null>>([null]);
  const [currentCursor, setCurrentCursor] = useState<string | null>(null);
  const [loadingList, setLoadingList] = useState(false);

  const [timeline, setTimeline] = useState<SessionTimelineResponse | null>(null);
  const [loadingTimeline, setLoadingTimeline] = useState(false);
  const [refreshingTimeline, setRefreshingTimeline] = useState(false);
  const [timelineError, setTimelineError] = useState<string | null>(null);
  const [hasPendingTimelineUpdate, setHasPendingTimelineUpdate] = useState(false);
  const [snapshotLoadedAtUtc, setSnapshotLoadedAtUtc] = useState<string | null>(null);
  const [isNarrow, setIsNarrow] = useState(typeof window !== 'undefined' && window.innerWidth < 1240);

  const mountedRef = useRef(true);
  const selectedSessionIdRef = useRef<string | null>(selectedSessionId);
  selectedSessionIdRef.current = selectedSessionId;
  const onSelectSessionRef = useRef(onSelectSession);
  onSelectSessionRef.current = onSelectSession;
  const timelineRef = useRef<SessionTimelineResponse | null>(timeline);
  timelineRef.current = timeline;

  const listQueryKey = useMemo(
    () => JSON.stringify({ filter, sortBy, sortDir, cursor: currentCursor }),
    [filter, sortBy, sortDir, currentCursor]
  );
  const listParamsRef = useRef({ filter, sortBy, sortDir, cursor: currentCursor });
  listParamsRef.current = { filter, sortBy, sortDir, cursor: currentCursor };
  const listReqSeqRef = useRef(0);
  const listInFlightRef = useRef<{ queryKey: string; seq: number } | null>(null);
  const listPendingRefreshRef = useRef(false);
  const prevListQueryKeyRef = useRef<string | null>(null);

  const timelineReqSeqRef = useRef(0);
  const timelineInFlightRef = useRef<{ sessionId: string; page: number; pageSize: number; seq: number } | null>(
    null
  );
  const timelinePendingAutoRef = useRef(false);
  const timelinePendingManualRef = useRef(false);
  const timelinePageRef = useRef(1);
  const timelinePageSizeRef = useRef(DEFAULT_TIMELINE_PAGE_SIZE);
  const selectedEventIdRef = useRef<string | null>(selectedEventId);
  selectedEventIdRef.current = selectedEventId;
  const prevRefreshTickRef = useRef(refreshTick);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    const onResize = () => setIsNarrow(window.innerWidth < 1240);
    window.addEventListener('resize', onResize);
    return () => window.removeEventListener('resize', onResize);
  }, []);

  const loadSessionList = useCallback((targetQueryKey: string, isBackgroundRefresh: boolean) => {
    const inFlight = listInFlightRef.current;
    if (inFlight && inFlight.queryKey === targetQueryKey) {
      listPendingRefreshRef.current = true;
      return;
    }

    const requestSeq = ++listReqSeqRef.current;
    listInFlightRef.current = { queryKey: targetQueryKey, seq: requestSeq };
    listPendingRefreshRef.current = false;

    if (!isBackgroundRefresh) {
      setLoadingList(true);
    }

    const params = listParamsRef.current;
    getBridge()
      .listSessions({
        filter: withQueryTimezone(params.filter),
        sortBy: params.sortBy,
        sortDir: params.sortDir,
        cursor: params.cursor,
        limit: 50
      })
      .then((res) => {
        if (!mountedRef.current || listReqSeqRef.current !== requestSeq) return;
        setSessions(res.items);
        setTotalCount(res.totalCount);
        setNextCursor(res.nextCursor);
        if (!selectedSessionIdRef.current && res.items.length > 0) {
          onSelectSessionRef.current(res.items[0].id);
        }
      })
      .catch(() => {})
      .finally(() => {
        if (listInFlightRef.current?.seq === requestSeq) {
          listInFlightRef.current = null;
        }
        if (mountedRef.current && listReqSeqRef.current === requestSeq) {
          setLoadingList(false);
          if (listPendingRefreshRef.current) {
            listPendingRefreshRef.current = false;
            loadSessionList(targetQueryKey, true);
          }
        }
      });
  }, []);

  useEffect(() => {
    const isQueryChanged = prevListQueryKeyRef.current !== listQueryKey;
    prevListQueryKeyRef.current = listQueryKey;
    loadSessionList(listQueryKey, !isQueryChanged);
  }, [listQueryKey, refreshTick, loadSessionList]);

  const loadTimeline = useCallback(
    (sessionId: string, options: { manual: boolean; isInitial: boolean }) => {
      const page = timelinePageRef.current;
      const pageSize = timelinePageSizeRef.current;
      const inFlight = timelineInFlightRef.current;
      if (
        inFlight &&
        inFlight.sessionId === sessionId &&
        inFlight.page === page &&
        inFlight.pageSize === pageSize
      ) {
        if (options.manual) {
          timelinePendingManualRef.current = true;
        } else {
          timelinePendingAutoRef.current = true;
        }
        return;
      }

      const requestSeq = ++timelineReqSeqRef.current;
      timelineInFlightRef.current = { sessionId, page, pageSize, seq: requestSeq };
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
        .getSessionTimeline(sessionId, {
          page,
          pageSize,
          locateEventId: selectedEventIdRef.current
        })
        .then((res) => {
          if (!mountedRef.current) return;
          if (timelineReqSeqRef.current !== requestSeq || selectedSessionIdRef.current !== sessionId) {
            return;
          }

          timelineRef.current = res;
          setTimeline(res);
          setSnapshotLoadedAtUtc(new Date().toISOString());
          setTimelineError(null);

          const isLong = isLongSessionTimeline(res);
          const pendingManual = timelinePendingManualRef.current;
          const pendingAuto = timelinePendingAutoRef.current;
          timelinePendingManualRef.current = false;
          timelinePendingAutoRef.current = false;

          if (timelineInFlightRef.current?.seq === requestSeq) {
            timelineInFlightRef.current = null;
          }
          setLoadingTimeline(false);
          setRefreshingTimeline(false);

          const latestPage = timelinePageRef.current;
          const latestPageSize = timelinePageSizeRef.current;
          if (latestPage !== page || latestPageSize !== pageSize) {
            loadTimeline(sessionId, { manual: false, isInitial: false });
          } else if (pendingManual) {
            loadTimeline(sessionId, { manual: true, isInitial: false });
          } else if (pendingAuto) {
            if (isLong) {
              setHasPendingTimelineUpdate(true);
            } else {
              setHasPendingTimelineUpdate(false);
              loadTimeline(sessionId, { manual: false, isInitial: false });
            }
          } else {
            setHasPendingTimelineUpdate(false);
          }
        })
        .catch(() => {
          if (!mountedRef.current) return;
          if (timelineReqSeqRef.current !== requestSeq || selectedSessionIdRef.current !== sessionId) {
            return;
          }
          if (timelineInFlightRef.current?.seq === requestSeq) {
            timelineInFlightRef.current = null;
          }
          setLoadingTimeline(false);
          setRefreshingTimeline(false);
          if (hasCurrentTimeline) {
            setTimelineError('刷新会话时间线失败，当前继续展示已加载快照。');
          } else {
            timelineRef.current = null;
            setTimeline(null);
            setTimelineError('加载会话时间线失败，请点击手动刷新重试。');
          }
        });
    },
    []
  );

  // Only reset timeline state when switching sessions
  useEffect(() => {
    selectedSessionIdRef.current = selectedSessionId;
    timelinePendingAutoRef.current = false;
    timelinePendingManualRef.current = false;

    timelineRef.current = null;
    timelinePageRef.current = 1;
    timelinePageSizeRef.current = DEFAULT_TIMELINE_PAGE_SIZE;
    setTimeline(null);
    setTimelineError(null);
    setHasPendingTimelineUpdate(false);
    setSnapshotLoadedAtUtc(null);
    setRefreshingTimeline(false);

    if (!selectedSessionId) {
      timelineReqSeqRef.current += 1;
      timelineInFlightRef.current = null;
      setLoadingTimeline(false);
      return;
    }

    loadTimeline(selectedSessionId, { manual: false, isInitial: true });
  }, [selectedSessionId, loadTimeline]);

  const prevSelectedEventIdRef = useRef<string | null>(selectedEventId);
  useEffect(() => {
    if (prevSelectedEventIdRef.current === selectedEventId) return;
    prevSelectedEventIdRef.current = selectedEventId;
    const sid = selectedSessionIdRef.current;
    if (!sid || !timelineRef.current || timelineRef.current.session.id !== sid) return;
    loadTimeline(sid, { manual: false, isInitial: false });
  }, [selectedEventId, loadTimeline]);

  // Handle background auto-refresh ticks without flashing empty or resetting timeline pagination
  useEffect(() => {
    if (prevRefreshTickRef.current === refreshTick) return;
    prevRefreshTickRef.current = refreshTick;

    const sid = selectedSessionIdRef.current;
    if (!sid) return;

    const currentTl = timelineRef.current;
    if (currentTl && currentTl.session.id === sid && isLongSessionTimeline(currentTl)) {
      setHasPendingTimelineUpdate(true);
      return;
    }

    loadTimeline(sid, { manual: false, isInitial: false });
  }, [refreshTick, loadTimeline]);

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
  const comparableRequestCount = activeTimeline ? countComparableRequests(activeTimeline) : 0;

  const handleTimelinePageRequest = useCallback(
    (page: number, pageSize: number) => {
      timelinePageRef.current = page;
      timelinePageSizeRef.current = pageSize;
      const sid = selectedSessionIdRef.current;
      if (!sid) return;
      loadTimeline(sid, { manual: false, isInitial: false });
    },
    [loadTimeline]
  );

  const handleSessionKeyDown = (e: React.KeyboardEvent<HTMLDivElement>) => {
    if (sessions.length === 0) return;
    const idx = sessions.findIndex((s) => s.id === selectedSessionId);
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      const next = sessions[Math.min(sessions.length - 1, idx + 1)];
      if (next) onSelectSession(next.id);
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      const prev = sessions[Math.max(0, idx - 1)];
      if (prev) onSelectSession(prev.id);
    }
  };

  return (
    <div className="stack" style={{ gap: 12 }}>
      <FilterBar
        filter={filter}
        onChange={(next) => {
          setCurrentCursor(null);
          setCursorHistory([null]);
          onFilterChange(next);
        }}
        projects={projects}
        models={models}
        showSearch
        onExport={onExport}
        exportCsvLabel="导出会话脱敏 CSV"
        exportJsonLabel="导出会话脱敏 JSON"
      />

      <div className={`sessions-layout ${isNarrow ? 'no-drawer' : ''}`}>
        {/* Left: Searchable & Sortable Session List */}
        <div className="pane" tabIndex={0} onKeyDown={handleSessionKeyDown}>
          <div className="pane-header">
            <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', marginBottom: 8 }}>
              <span style={{ fontWeight: 700, fontSize: 13 }}>会话列表 ({totalCount})</span>
              <span style={{ fontSize: 11, color: 'var(--text-muted)' }}>↑/↓ 键盘切换</span>
            </div>
            <div style={{ display: 'flex', gap: 6 }}>
              <select
                className="select"
                style={{ flex: 1, height: 28, fontSize: 12 }}
                value={sortBy}
                onChange={(e) => onSortChange(e.target.value as SessionSortField, sortDir)}
              >
                <option value="recent_activity">按最近活动排序</option>
                <option value="known_usage">按已知用量排序（未知排后）</option>
                <option value="duration">按耗时排序（未知排后）</option>
              </select>
              <button
                className="btn btn-sm"
                onClick={() => onSortChange(sortBy, sortDir === 'desc' ? 'asc' : 'desc')}
              >
                {sortDir === 'desc' ? '降序 ↓' : '升序 ↑'}
              </button>
            </div>
          </div>

          <div className="pane-body">
            {loadingList && sessions.length === 0 && <div className="empty-state">加载会话中...</div>}
            {!loadingList && sessions.length === 0 && (
              <div className="empty-state">当前筛选条件下暂无会话记录</div>
            )}

            {sessions.map((ses) => (
              <div
                key={ses.id}
                className={`session-row ${ses.id === selectedSessionId ? 'active' : ''}`}
                onClick={() => onSelectSession(ses.id)}
              >
                <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 6 }}>
                  <AgentBadge agent={ses.agent} />
                  <span style={{ fontSize: 11, color: 'var(--text-muted)' }} className="num">
                    {ses.endUtc ? formatLocalTime(ses.endUtc).slice(5, 16) : '未定日期'}
                  </span>
                </div>
                <div className="mono" style={{ marginTop: 6, fontWeight: 600, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                  {ses.externalId}
                </div>
                <div style={{ fontSize: 11.5, color: 'var(--text-secondary)', marginTop: 3 }}>
                  {ses.projectKey || '未知项目'} · {ses.model || '未知模型'}
                </div>
                <div style={{ display: 'flex', justifyContent: 'space-between', marginTop: 6, fontSize: 11.5, color: 'var(--text-muted)' }} className="num">
                  <span>轮次 {ses.turnsCount} · 请求 {formatNumber(ses.confirmedRequests)}</span>
                  <span>
                    输入 {ses.knownTotalInput !== null ? formatNumber(ses.knownTotalInput) : '—'}
                  </span>
                </div>
                {(ses.hasCompaction || ses.hasTruncation || ses.toolFailureCount > 0) && (
                  <div style={{ display: 'flex', gap: 4, flexWrap: 'wrap', marginTop: 5 }}>
                    {ses.hasCompaction && <span className="badge badge-warn">含压缩</span>}
                    {ses.hasTruncation && <span className="badge badge-warn">含截断</span>}
                    {ses.toolFailureCount > 0 && <span className="badge badge-err">工具失败 {ses.toolFailureCount}</span>}
                  </div>
                )}
              </div>
            ))}
          </div>

          <div
            style={{
              padding: '8px 12px',
              borderTop: '1px solid var(--border)',
              display: 'flex',
              justifyContent: 'space-between',
              alignItems: 'center',
              fontSize: 12
            }}
          >
            <button
              className="btn btn-sm"
              disabled={cursorHistory.length <= 1}
              onClick={() => {
                const nextHist = cursorHistory.slice(0, -1);
                setCursorHistory(nextHist);
                setCurrentCursor(nextHist[nextHist.length - 1] ?? null);
              }}
            >
              上一页
            </button>
            <span style={{ color: 'var(--text-muted)' }}>第 {cursorHistory.length} 页</span>
            <button
              className="btn btn-sm"
              disabled={!nextCursor}
              onClick={() => {
                if (!nextCursor) return;
                setCursorHistory([...cursorHistory, nextCursor]);
                setCurrentCursor(nextCursor);
              }}
            >
              下一页
            </button>
          </div>
        </div>

        {/* Middle: Session Timeline */}
        <div className="pane">
          <div className="pane-header" style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 10 }}>
            {activeTimeline ? (
              <>
                <div style={{ minWidth: 0 }}>
                  <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
                    <AgentBadge agent={activeTimeline.session.agent} />
                    <span className="mono" style={{ fontWeight: 700, overflow: 'hidden', textOverflow: 'ellipsis' }}>
                      {activeTimeline.session.externalId}
                    </span>
                    <QualityBadge quality={activeTimeline.session.usageQuality} />
                    {isLongSession && (
                      <span className={`badge ${hasPendingTimelineUpdate ? 'badge-warn' : 'badge-info'}`}>
                        {hasPendingTimelineUpdate ? '快照有更新' : '长会话快照'}
                      </span>
                    )}
                  </div>
                  <div style={{ fontSize: 11.5, color: 'var(--text-muted)', marginTop: 3 }} className="num">
                    耗时：{formatDurationMs(activeTimeline.session.durationMs)} · 最近请求输入（近似上下文）：
                    {activeTimeline.session.latestRequestInput !== null
                      ? formatNumber(activeTimeline.session.latestRequestInput)
                      : '—'}{' '}
                    · 累计可核对输入：
                    {activeTimeline.session.knownTotalInput !== null
                      ? formatNumber(activeTimeline.session.knownTotalInput)
                      : '—'}
                    {refreshingTimeline ? ' · 正在同步时间线...' : ''}
                  </div>
                </div>
                <div style={{ display: 'flex', gap: 6, flexShrink: 0, flexWrap: 'wrap' }}>
                  {selectedSessionId && (
                    <button
                      className={`btn btn-sm ${hasPendingTimelineUpdate ? 'btn-primary' : ''}`}
                      disabled={loadingTimeline || refreshingTimeline}
                      onClick={() =>
                        loadTimeline(selectedSessionId, {
                          manual: true,
                          isInitial: !activeTimeline
                        })
                      }
                      title="手动刷新当前会话时间线并保留当前页码与选中事件"
                    >
                      {refreshingTimeline
                        ? '正在刷新...'
                        : isLongSession
                          ? hasPendingTimelineUpdate
                            ? '刷新快照（有新数据）'
                            : '刷新快照'
                          : '刷新'}
                    </button>
                  )}
                  {comparableRequestCount >= 2 && (
                    <button
                      className="btn btn-sm btn-primary"
                      onClick={() => onOpenContextCompare(activeTimeline.session.id)}
                    >
                      上下文双点对比
                    </button>
                  )}
                </div>
              </>
            ) : (
              <>
                <span style={{ fontWeight: 700, fontSize: 13 }}>会话时间线</span>
                {selectedSessionId && (
                  <button
                    className="btn btn-sm"
                    disabled={loadingTimeline || refreshingTimeline}
                    onClick={() =>
                      loadTimeline(selectedSessionId, {
                        manual: true,
                        isInitial: true
                      })
                    }
                  >
                    {loadingTimeline ? '加载中...' : '重试加载'}
                  </button>
                )}
              </>
            )}
          </div>

          {activeTimeline && isLongSession && (
            <div
              style={{
                padding: '6px 12px',
                borderBottom: '1px solid var(--border)',
                background: hasPendingTimelineUpdate ? '#fffbeb' : 'var(--surface-subtle)',
                fontSize: 11.5,
                color: 'var(--text-secondary)',
                display: 'flex',
                justifyContent: 'space-between',
                alignItems: 'center',
                flexWrap: 'wrap',
                gap: 6,
                flexShrink: 0
              }}
            >
              <span className="num">
                长会话快照模式（{formatNumber(timelineEventCount)} 条事件
                {snapshotLoadedAtUtc ? ` · 快照于 ${formatLocalTime(snapshotLoadedAtUtc).slice(11)}` : ''}）：
                {hasPendingTimelineUpdate
                  ? '后台采集有新事件，已暂停自动重载以避免打断翻页，请点击「刷新快照」手动同步。'
                  : '已暂停自动重载以保留当前页码与阅读位置，可随时点击「刷新快照」手动同步。'}
              </span>
            </div>
          )}

          {timelineError && (
            <div
              style={{
                padding: '6px 12px',
                borderBottom: '1px solid var(--border)',
                background: '#fffbeb',
                color: '#92400e',
                fontSize: 12,
                flexShrink: 0
              }}
            >
              {timelineError}
            </div>
          )}

          <SessionTimelineView
            sessionId={selectedSessionId}
            timeline={activeTimeline}
            loading={loadingTimeline && !activeTimeline}
            selectedEventId={selectedEventId}
            onSelectEvent={onSelectEvent}
            onSelectSession={onSelectSession}
            onRequestPage={handleTimelinePageRequest}
          />
        </div>

        {/* Right: Evidence Drawer (inline on wide screen, overlay on narrow screen) */}
        {!isNarrow && <EvidenceDrawer eventId={selectedEventId} />}
      </div>

      {isNarrow && selectedEventId && (
        <EvidenceDrawer eventId={selectedEventId} overlay onClose={() => onSelectEvent(null)} />
      )}
    </div>
  );
};
