import React, { useEffect, useMemo, useRef, useState } from 'react';
import { formatDurationMs, formatLocalTime, formatMetric, formatNumber } from '../../shared/format';
import type { SessionTimelineResponse, TimelineEventItem, TimelineTurnGroup } from '../../shared/types';
import { LinkBadge } from './Badge';

export const MAX_TIMELINE_EVENTS_PER_PAGE = 200;
const PAGE_SIZE_OPTIONS = [50, 100, 200] as const;
const MAX_PAGE_HISTORY = 30;
const INITIAL_CHILD_SESSIONS_VISIBLE = 12;

interface FlatTimelineEntry {
  event: TimelineEventItem;
  turn: TimelineTurnGroup | null;
  indexInGroup: number;
  globalIndex: number;
}

interface RenderTimelineGroup {
  key: string;
  turn: TimelineTurnGroup | null;
  entries: FlatTimelineEntry[];
  totalInGroup: number;
  firstOrdinalInGroup: number;
  lastOrdinalInGroup: number;
}

interface SessionTimelineViewProps {
  sessionId: string | null;
  timeline: SessionTimelineResponse | null;
  loading: boolean;
  selectedEventId: string | null;
  onSelectEvent: (eventId: string) => void;
  onSelectSession: (sessionId: string) => void;
  onRequestPage?: (page: number, pageSize: number) => void;
}

export const SessionTimelineView: React.FC<SessionTimelineViewProps> = ({
  sessionId,
  timeline,
  loading,
  selectedEventId,
  onSelectEvent,
  onSelectSession,
  onRequestPage
}) => {
  const [pageSize, setPageSize] = useState<number>(MAX_TIMELINE_EVENTS_PER_PAGE);
  const [currentPage, setCurrentPage] = useState<number>(1);
  const [pageHistory, setPageHistory] = useState<number[]>([]);
  const [pageJumpInput, setPageJumpInput] = useState<string>('1');
  const [eventJumpInput, setEventJumpInput] = useState<string>('');
  const [turnJumpInput, setTurnJumpInput] = useState<string>('');
  const [jumpNotice, setJumpNotice] = useState<string | null>(null);
  const [highlightedEventId, setHighlightedEventId] = useState<string | null>(null);
  const [pendingScrollEventId, setPendingScrollEventId] = useState<string | null>(null);
  const [pendingScrollGlobalIndex, setPendingScrollGlobalIndex] = useState<number | null>(null);
  const [showAllChildSessions, setShowAllChildSessions] = useState<boolean>(false);

  const paneBodyRef = useRef<HTMLDivElement | null>(null);

  // Reset pagination, jump inputs, and backtrack history whenever switching sessions
  useEffect(() => {
    setCurrentPage(1);
    setPageHistory([]);
    setPageJumpInput('1');
    setEventJumpInput('');
    setTurnJumpInput('');
    setJumpNotice(null);
    setHighlightedEventId(null);
    setPendingScrollEventId(null);
    setPendingScrollGlobalIndex(null);
    setShowAllChildSessions(false);
    if (paneBodyRef.current) {
      paneBodyRef.current.scrollTop = 0;
    }
  }, [sessionId]);

  const activeTimeline =
    timeline && (!sessionId || timeline.session.id === sessionId) ? timeline : null;
  const showInitialLoading = loading && !activeTimeline;
  const isServerPaged = Boolean(activeTimeline?.pagination);
  const turnIndexById = useMemo(() => {
    const map = new Map<
      string,
      NonNullable<SessionTimelineResponse['turnIndex']>[number]
    >();
    const items = activeTimeline?.turnIndex ?? [];
    for (let i = 0; i < items.length; i++) {
      map.set(items[i].turnId, items[i]);
    }
    return map;
  }, [activeTimeline]);

  // Flatten turn events and unassigned events in one linear pass for O(1) page slicing
  const flatData = useMemo(() => {
    if (!activeTimeline) {
      return {
        entries: [] as FlatTimelineEntry[],
        emptyTurns: [] as TimelineTurnGroup[],
        turnFirstGlobalIndex: new Map<number, number>(),
        turnSequencesWithEvents: [] as number[],
        turnCount: 0,
        turnEventCount: 0,
        unassignedCount: 0,
        unassignedStartIndex: -1,
        totalEvents: 0
      };
    }

    const entries: FlatTimelineEntry[] = [];
    const emptyTurns: TimelineTurnGroup[] = [];
    const turnFirstGlobalIndex = new Map<number, number>();
    const turnSequencesWithEvents: number[] = [];
    const serverPaged = Boolean(activeTimeline.pagination);
    const startIndex = activeTimeline.pagination?.startIndex ?? 0;

    if (serverPaged && activeTimeline.turnIndex) {
      for (let t = 0; t < activeTimeline.turnIndex.length; t++) {
        const turnMeta = activeTimeline.turnIndex[t];
        if (turnMeta.eventCount === 0) {
          emptyTurns.push({
            turnId: turnMeta.turnId,
            externalId: turnMeta.externalId,
            sequence: turnMeta.sequence,
            status: turnMeta.status,
            basis: turnMeta.basis,
            startedAtUtc: turnMeta.startedAtUtc,
            endedAtUtc: turnMeta.endedAtUtc,
            events: []
          });
          continue;
        }
        if (turnMeta.firstGlobalIndex !== null && !turnFirstGlobalIndex.has(turnMeta.sequence)) {
          turnFirstGlobalIndex.set(turnMeta.sequence, turnMeta.firstGlobalIndex);
          turnSequencesWithEvents.push(turnMeta.sequence);
        }
      }
    }

    for (let t = 0; t < activeTimeline.turns.length; t++) {
      const turn = activeTimeline.turns[t];
      if (turn.events.length === 0) {
        if (!serverPaged) emptyTurns.push(turn);
        continue;
      }
      const turnMeta = turnIndexById.get(turn.turnId);
      const turnStartIndex = turnMeta?.firstGlobalIndex ?? (serverPaged ? startIndex : entries.length);
      if (!serverPaged && !turnFirstGlobalIndex.has(turn.sequence)) {
        turnFirstGlobalIndex.set(turn.sequence, entries.length);
        turnSequencesWithEvents.push(turn.sequence);
      }
      for (let e = 0; e < turn.events.length; e++) {
        const globalIndex = serverPaged ? startIndex + entries.length : entries.length;
        entries.push({
          event: turn.events[e],
          turn,
          indexInGroup: serverPaged ? globalIndex - turnStartIndex : e,
          globalIndex
        });
      }
    }

    const turnEventCount = serverPaged
      ? (activeTimeline.pagination?.turnEventCount ?? entries.length)
      : entries.length;
    const unassignedCount = serverPaged
      ? (activeTimeline.pagination?.unassignedEventCount ?? activeTimeline.unassignedEvents.length)
      : activeTimeline.unassignedEvents.length;
    const unassignedStartIndex = serverPaged
      ? (activeTimeline.pagination?.unassignedStartIndex ?? -1)
      : activeTimeline.unassignedEvents.length > 0
        ? entries.length
        : -1;

    for (let u = 0; u < activeTimeline.unassignedEvents.length; u++) {
      const globalIndex = serverPaged ? startIndex + entries.length : entries.length;
      entries.push({
        event: activeTimeline.unassignedEvents[u],
        turn: null,
        indexInGroup: serverPaged && unassignedStartIndex >= 0 ? globalIndex - unassignedStartIndex : u,
        globalIndex
      });
    }

    return {
      entries,
      emptyTurns,
      turnFirstGlobalIndex,
      turnSequencesWithEvents,
      turnCount: serverPaged ? (activeTimeline.turnIndex?.length ?? activeTimeline.turns.length) : activeTimeline.turns.length,
      turnEventCount,
      unassignedCount,
      unassignedStartIndex,
      totalEvents: serverPaged
        ? (activeTimeline.pagination?.totalEvents ?? entries.length)
        : entries.length
    };
  }, [activeTimeline, turnIndexById]);

  const effectivePageSize = Math.min(MAX_TIMELINE_EVENTS_PER_PAGE, Math.max(1, pageSize));
  const totalPages = isServerPaged
    ? Math.max(1, activeTimeline?.pagination?.totalPages ?? 1)
    : Math.max(1, Math.ceil(flatData.totalEvents / effectivePageSize));
  const safePage = Math.min(Math.max(1, currentPage), totalPages);
  const pageStartIndex = isServerPaged
    ? (activeTimeline?.pagination?.startIndex ?? 0)
    : (safePage - 1) * effectivePageSize;
  const pageEndIndex = isServerPaged
    ? (activeTimeline?.pagination?.endIndex ?? flatData.entries.length)
    : Math.min(flatData.totalEvents, pageStartIndex + effectivePageSize);

  useEffect(() => {
    if (currentPage > totalPages) {
      setCurrentPage(totalPages);
      setPageJumpInput(String(totalPages));
      if (isServerPaged && onRequestPage) {
        onRequestPage(totalPages, effectivePageSize);
      }
    }
  }, [currentPage, totalPages, isServerPaged, onRequestPage, effectivePageSize]);

  const pageEntries = useMemo(
    () => (isServerPaged ? flatData.entries : flatData.entries.slice(pageStartIndex, pageEndIndex)),
    [flatData.entries, pageStartIndex, pageEndIndex, isServerPaged]
  );

  // Group at most 200 sliced entries back into turn / unassigned visual blocks
  const renderGroups = useMemo<RenderTimelineGroup[]>(() => {
    const groups: RenderTimelineGroup[] = [];
    for (let i = 0; i < pageEntries.length; i++) {
      const entry = pageEntries[i];
      const groupKey = entry.turn ? entry.turn.turnId : '__unassigned__';
      const lastGroup = groups[groups.length - 1];
      if (lastGroup && lastGroup.key === groupKey) {
        lastGroup.entries.push(entry);
        lastGroup.lastOrdinalInGroup = entry.indexInGroup + 1;
      } else {
        groups.push({
          key: groupKey,
          turn: entry.turn,
          entries: [entry],
          totalInGroup: entry.turn
            ? (turnIndexById.get(entry.turn.turnId)?.eventCount ?? entry.turn.events.length)
            : flatData.unassignedCount,
          firstOrdinalInGroup: entry.indexInGroup + 1,
          lastOrdinalInGroup: entry.indexInGroup + 1
        });
      }
    }
    return groups;
  }, [pageEntries, flatData.unassignedCount, turnIndexById]);

  const selectedEventGlobalIndex = useMemo(() => {
    if (!selectedEventId || flatData.totalEvents === 0) return -1;
    for (let i = 0; i < flatData.entries.length; i++) {
      if (flatData.entries[i].event.id === selectedEventId) return flatData.entries[i].globalIndex;
    }
    if (isServerPaged && typeof activeTimeline?.pagination?.selectedEventGlobalIndex === 'number') {
      return activeTimeline.pagination.selectedEventGlobalIndex;
    }
    return -1;
  }, [flatData.entries, flatData.totalEvents, selectedEventId, isServerPaged, activeTimeline]);

  const selectedEventPage =
    selectedEventGlobalIndex >= 0
      ? Math.floor(selectedEventGlobalIndex / effectivePageSize) + 1
      : isServerPaged && typeof activeTimeline?.pagination?.selectedEventPage === 'number'
        ? activeTimeline.pagination.selectedEventPage
        : null;
  const isSelectedEventOnOtherPage = selectedEventPage !== null && selectedEventPage !== safePage;

  const unassignedStartPage =
    flatData.unassignedStartIndex >= 0
      ? Math.floor(flatData.unassignedStartIndex / effectivePageSize) + 1
      : null;
  const isViewingUnassigned =
    flatData.unassignedStartIndex >= 0 && pageEndIndex > flatData.unassignedStartIndex;

  useEffect(() => {
    if (pendingScrollGlobalIndex === null) return;
    for (let i = 0; i < pageEntries.length; i++) {
      if (pageEntries[i].globalIndex === pendingScrollGlobalIndex) {
        setPendingScrollEventId(pageEntries[i].event.id);
        setHighlightedEventId(pageEntries[i].event.id);
        setPendingScrollGlobalIndex(null);
        return;
      }
    }
  }, [pendingScrollGlobalIndex, pageEntries]);

  useEffect(() => {
    if (!pendingScrollEventId || !paneBodyRef.current) return;
    const rows = paneBodyRef.current.querySelectorAll<HTMLElement>('[data-timeline-event-id]');
    let found = false;
    for (let i = 0; i < rows.length; i++) {
      if (rows[i].dataset.timelineEventId === pendingScrollEventId) {
        rows[i].scrollIntoView({ block: 'center' });
        found = true;
        break;
      }
    }
    if (found || !isServerPaged) {
      setPendingScrollEventId(null);
    }
  }, [pendingScrollEventId, safePage, pageEntries, isServerPaged]);

  const goToPage = (
    targetPage: number,
    options?: {
      recordHistory?: boolean;
      scrollToEventId?: string | null;
      highlightEventId?: string | null;
      notice?: string | null;
    }
  ) => {
    const clamped = Math.min(Math.max(1, Math.trunc(targetPage)), totalPages);
    if (options?.recordHistory !== false && clamped !== safePage) {
      setPageHistory((prev) => {
        const last = prev[prev.length - 1];
        const next = last === safePage ? prev : [...prev, safePage];
        return next.length > MAX_PAGE_HISTORY ? next.slice(next.length - MAX_PAGE_HISTORY) : next;
      });
    }
    setCurrentPage(clamped);
    setPageJumpInput(String(clamped));
    setJumpNotice(options?.notice ?? null);
    setHighlightedEventId(options?.highlightEventId ?? null);
    if (isServerPaged && onRequestPage && clamped !== (activeTimeline?.pagination?.page ?? safePage)) {
      onRequestPage(clamped, effectivePageSize);
    }
    if (options?.scrollToEventId) {
      setPendingScrollEventId(options.scrollToEventId);
    } else {
      setPendingScrollEventId(null);
      if (paneBodyRef.current) {
        paneBodyRef.current.scrollTop = 0;
      }
    }
  };

  const handleBacktrack = () => {
    if (pageHistory.length === 0) return;
    const prevPage = pageHistory[pageHistory.length - 1];
    setPageHistory((prev) => prev.slice(0, -1));
    goToPage(prevPage, { recordHistory: false, notice: null });
  };

  const handlePageJumpSubmit = () => {
    const parsed = Number.parseInt(pageJumpInput.trim(), 10);
    if (!Number.isFinite(parsed)) {
      setJumpNotice(`请输入 1–${formatNumber(totalPages)} 之间的页码`);
      return;
    }
    const clamped = Math.min(Math.max(1, parsed), totalPages);
    goToPage(clamped, {
      notice: clamped !== parsed ? `页码已自动约束到有效范围（第 ${formatNumber(clamped)} 页）` : null
    });
  };

  const handleEventJumpSubmit = () => {
    if (flatData.totalEvents === 0) return;
    const parsed = Number.parseInt(eventJumpInput.trim(), 10);
    if (!Number.isFinite(parsed)) {
      setJumpNotice(`请输入 1–${formatNumber(flatData.totalEvents)} 之间的事件序号`);
      return;
    }
    const clampedOrdinal = Math.min(Math.max(1, parsed), flatData.totalEvents);
    const targetPage = Math.floor((clampedOrdinal - 1) / effectivePageSize) + 1;
    setEventJumpInput(String(clampedOrdinal));
    if (isServerPaged) {
      setPendingScrollGlobalIndex(clampedOrdinal - 1);
      goToPage(targetPage, {
        notice:
          clampedOrdinal !== parsed
            ? `已定位到边界事件 #${formatNumber(clampedOrdinal)}（第 ${formatNumber(targetPage)} 页）`
            : `已定位到事件 #${formatNumber(clampedOrdinal)}（第 ${formatNumber(targetPage)} 页）`
      });
      return;
    }
    const targetEntry = flatData.entries[clampedOrdinal - 1];
    goToPage(targetPage, {
      scrollToEventId: targetEntry.event.id,
      highlightEventId: targetEntry.event.id,
      notice:
        clampedOrdinal !== parsed
          ? `已定位到边界事件 #${formatNumber(clampedOrdinal)}（第 ${formatNumber(targetPage)} 页）`
          : `已定位到事件 #${formatNumber(clampedOrdinal)}（第 ${formatNumber(targetPage)} 页）`
    });
  };

  const handleTurnJumpSubmit = () => {
    if (flatData.turnSequencesWithEvents.length === 0) return;
    const parsed = Number.parseInt(turnJumpInput.trim(), 10);
    if (!Number.isFinite(parsed)) {
      const firstSeq = flatData.turnSequencesWithEvents[0];
      const lastSeq = flatData.turnSequencesWithEvents[flatData.turnSequencesWithEvents.length - 1];
      setJumpNotice(`请输入有效轮次序号（第 ${formatNumber(firstSeq)}–${formatNumber(lastSeq)} 轮）`);
      return;
    }

    let matchedSeq = parsed;
    let targetGlobalIndex = flatData.turnFirstGlobalIndex.get(parsed);
    let exactMatch = true;

    if (targetGlobalIndex === undefined) {
      exactMatch = false;
      let nearestSeq = flatData.turnSequencesWithEvents[flatData.turnSequencesWithEvents.length - 1];
      for (let i = 0; i < flatData.turnSequencesWithEvents.length; i++) {
        if (flatData.turnSequencesWithEvents[i] >= parsed) {
          nearestSeq = flatData.turnSequencesWithEvents[i];
          break;
        }
      }
      matchedSeq = nearestSeq;
      targetGlobalIndex = flatData.turnFirstGlobalIndex.get(nearestSeq) ?? 0;
    }

    const targetPage = Math.floor(targetGlobalIndex / effectivePageSize) + 1;
    setTurnJumpInput(String(matchedSeq));
    if (isServerPaged) {
      setPendingScrollGlobalIndex(targetGlobalIndex);
      goToPage(targetPage, {
        notice: exactMatch
          ? `已定位到第 ${formatNumber(matchedSeq)} 轮起始事件（第 ${formatNumber(targetPage)} 页）`
          : `未找到第 ${formatNumber(parsed)} 轮，已定位至最接近的第 ${formatNumber(matchedSeq)} 轮`
      });
      return;
    }
    const targetEntry = flatData.entries[targetGlobalIndex];
    goToPage(targetPage, {
      scrollToEventId: targetEntry?.event.id ?? null,
      highlightEventId: targetEntry?.event.id ?? null,
      notice: exactMatch
        ? `已定位到第 ${formatNumber(matchedSeq)} 轮起始事件（第 ${formatNumber(targetPage)} 页）`
        : `未找到第 ${formatNumber(parsed)} 轮，已定位至最接近的第 ${formatNumber(matchedSeq)} 轮`
    });
  };

  const handlePageSizeChange = (nextSizeRaw: number) => {
    const nextSize = Math.min(MAX_TIMELINE_EVENTS_PER_PAGE, Math.max(1, nextSizeRaw));
    const nextPage = Math.floor(pageStartIndex / nextSize) + 1;
    setPageSize(nextSize);
    setCurrentPage(nextPage);
    setPageJumpInput(String(nextPage));
    setPageHistory([]);
    setJumpNotice(null);
    if (isServerPaged && onRequestPage) {
      onRequestPage(nextPage, nextSize);
    }
    if (paneBodyRef.current) {
      paneBodyRef.current.scrollTop = 0;
    }
  };

  const renderEventRow = (entry: FlatTimelineEntry, isUnassigned: boolean) => {
    const ev = entry.event;
    const isSelected = selectedEventId === ev.id;
    const isHighlighted = highlightedEventId === ev.id && !isSelected;

    return (
      <div
        key={ev.id}
        data-timeline-event-id={ev.id}
        className={`event-row ${isSelected ? 'selected' : ''}`}
        style={
          isHighlighted
            ? {
                background: '#f0f9ff',
                boxShadow: 'inset 3px 0 0 var(--accent)'
              }
            : undefined
        }
        onClick={() => onSelectEvent(ev.id)}
      >
        <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8 }}>
          <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap', minWidth: 0 }}>
            <span className="mono num" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
              #{formatNumber(entry.globalIndex + 1)}
            </span>
            <span className="badge badge-muted">{ev.kind}</span>
            {ev.stepIndex !== null && <span className="badge badge-info">step #{ev.stepIndex}</span>}
            {ev.hasCompaction && <span className="badge badge-warn">压缩边界</span>}
            {ev.hasCancellation && <span className="badge badge-err">已取消</span>}
            {ev.truncated && <span className="badge badge-warn">已截断</span>}
            <span style={{ fontWeight: 600, fontSize: 12.5 }}>{ev.summary}</span>
          </div>
          <span className="mono" style={{ color: 'var(--text-muted)', flexShrink: 0 }}>
            {isUnassigned
              ? ev.occurredAtUtc
                ? `${formatLocalTime(ev.occurredAtUtc).slice(11)} · @${ev.locator.offset}`
                : `@${ev.locator.offset}`
              : ev.occurredAtUtc
                ? formatLocalTime(ev.occurredAtUtc).slice(11)
                : `@${ev.locator.offset}`}
          </span>
        </div>

        {ev.usage && (
          <div
            style={{ display: 'flex', gap: 12, flexWrap: 'wrap', fontSize: 11.5, color: 'var(--text-secondary)' }}
            className="num"
          >
            <span>输入 {formatMetric(ev.usage.metrics.input)}</span>
            <span>缓存读 {formatMetric(ev.usage.metrics.cacheRead)}</span>
            {ev.usage.metrics.cacheWrite.value !== null && (
              <span>缓存写 {formatMetric(ev.usage.metrics.cacheWrite)}</span>
            )}
            <span>未缓存 {formatMetric(ev.usage.metrics.uncached)}</span>
            <span>输出 {formatMetric(ev.usage.metrics.output)}</span>
            <span className={`badge ${ev.usage.counted ? 'badge-ok' : 'badge-muted'}`}>
              {ev.usage.counted ? '计入' : '对账/不累加'}
            </span>
          </div>
        )}

        {ev.toolCalls.length > 0 && (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 4, marginTop: 2 }}>
            {ev.toolCalls.map((tc) => (
              <div
                key={tc.id}
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  gap: 8,
                  fontSize: 11.5,
                  background: '#f8fafc',
                  padding: '4px 8px',
                  borderRadius: 6
                }}
              >
                <span className="mono" style={{ fontWeight: 600 }}>
                  {tc.server ? `${tc.server}/${tc.tool}` : tc.tool}
                </span>
                <span
                  className={`badge ${
                    tc.status === 'success'
                      ? 'badge-ok'
                      : tc.status === 'failure'
                        ? 'badge-err'
                        : 'badge-warn'
                  }`}
                >
                  {tc.status === 'incomplete'
                    ? '未观察到结束'
                    : tc.status === 'orphan_result'
                      ? '孤立/未关联结果'
                      : tc.status}
                </span>
                <LinkBadge level={tc.linkLevel} />
                <span className="num" style={{ color: 'var(--text-muted)', marginLeft: 'auto' }}>
                  耗时 {formatDurationMs(tc.durationMs)}
                </span>
              </div>
            ))}
          </div>
        )}
      </div>
    );
  };

  const visibleChildSessions = activeTimeline
    ? showAllChildSessions
      ? activeTimeline.childSessions
      : activeTimeline.childSessions.slice(0, INITIAL_CHILD_SESSIONS_VISIBLE)
    : [];
  const hiddenChildSessionsCount = activeTimeline
    ? Math.max(0, activeTimeline.childSessions.length - visibleChildSessions.length)
    : 0;

  return (
    <>
      {activeTimeline && flatData.totalEvents > 0 && (
        <div
          style={{
            padding: '8px 12px',
            borderBottom: '1px solid var(--border)',
            background: 'var(--surface)',
            flexShrink: 0,
            display: 'flex',
            flexDirection: 'column',
            gap: 6
          }}
        >
          <div
            style={{
              display: 'flex',
              justifyContent: 'space-between',
              alignItems: 'center',
              flexWrap: 'wrap',
              gap: 6,
              fontSize: 12
            }}
          >
            <div className="num" style={{ color: 'var(--text-secondary)' }}>
              共 <strong>{formatNumber(flatData.totalEvents)}</strong> 条事件
              （{formatNumber(flatData.turnCount)} 轮 · {formatNumber(flatData.unassignedCount)} 条未归属）· 本页第{' '}
              <strong>
                {formatNumber(pageStartIndex + 1)}–{formatNumber(pageEndIndex)}
              </strong>{' '}
              条
            </div>

            <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
              <button
                className="btn btn-sm"
                disabled={pageHistory.length === 0}
                onClick={handleBacktrack}
                title="回溯到上一次查看的页码"
              >
                {pageHistory.length > 0
                  ? `回溯上页 (第 ${formatNumber(pageHistory[pageHistory.length - 1])} 页)`
                  : '回溯上页'}
              </button>

              {isSelectedEventOnOtherPage && selectedEventPage !== null && selectedEventId && (
                <button
                  className="btn btn-sm btn-primary"
                  onClick={() => {
                    if (isServerPaged && selectedEventGlobalIndex >= 0) {
                      setPendingScrollGlobalIndex(selectedEventGlobalIndex);
                    }
                    goToPage(selectedEventPage, {
                      scrollToEventId: selectedEventId,
                      notice: `已回到当前选中事件（第 ${formatNumber(selectedEventPage)} 页）`
                    });
                  }}
                >
                  定位选中事件 (第 {formatNumber(selectedEventPage)} 页)
                </button>
              )}

              {unassignedStartPage !== null && !isViewingUnassigned && (
                <button
                  className="btn btn-sm"
                  onClick={() => {
                    if (isServerPaged) {
                      setPendingScrollGlobalIndex(flatData.unassignedStartIndex);
                      goToPage(unassignedStartPage, {
                        notice: `已跳转至未归属事件起始位置（第 ${formatNumber(unassignedStartPage)} 页）`
                      });
                      return;
                    }
                    goToPage(unassignedStartPage, {
                      scrollToEventId: flatData.entries[flatData.unassignedStartIndex]?.event.id ?? null,
                      notice: `已跳转至未归属事件起始位置（第 ${formatNumber(unassignedStartPage)} 页）`
                    });
                  }}
                >
                  跳至未归属
                </button>
              )}
            </div>
          </div>

          <div
            style={{
              display: 'flex',
              alignItems: 'center',
              flexWrap: 'wrap',
              gap: 8,
              fontSize: 12
            }}
          >
            <div className="filter-group">
              <span>页码</span>
              <input
                type="number"
                min={1}
                max={totalPages}
                className="input num"
                style={{ width: 68, height: 26, padding: '0 6px', fontSize: 12 }}
                value={pageJumpInput}
                onChange={(e) => setPageJumpInput(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter') handlePageJumpSubmit();
                }}
                aria-label="跳转页码"
              />
              <span className="num" style={{ color: 'var(--text-muted)' }}>
                / {formatNumber(totalPages)}
              </span>
              <button className="btn btn-sm" onClick={handlePageJumpSubmit}>
                跳转
              </button>
            </div>

            <div className="filter-group">
              <span>事件 #</span>
              <input
                type="number"
                min={1}
                max={flatData.totalEvents}
                className="input num"
                style={{ width: 82, height: 26, padding: '0 6px', fontSize: 12 }}
                placeholder={`1–${flatData.totalEvents}`}
                value={eventJumpInput}
                onChange={(e) => setEventJumpInput(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter') handleEventJumpSubmit();
                }}
                aria-label="按事件序号定位"
              />
              <button className="btn btn-sm" onClick={handleEventJumpSubmit}>
                定位
              </button>
            </div>

            {flatData.turnSequencesWithEvents.length > 1 && (
              <div className="filter-group">
                <span>轮次 #</span>
                <input
                  type="number"
                  min={flatData.turnSequencesWithEvents[0]}
                  max={flatData.turnSequencesWithEvents[flatData.turnSequencesWithEvents.length - 1]}
                  className="input num"
                  style={{ width: 70, height: 26, padding: '0 6px', fontSize: 12 }}
                  placeholder={`${flatData.turnSequencesWithEvents[0]}–${flatData.turnSequencesWithEvents[flatData.turnSequencesWithEvents.length - 1]}`}
                  value={turnJumpInput}
                  onChange={(e) => setTurnJumpInput(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter') handleTurnJumpSubmit();
                  }}
                  aria-label="按轮次序号定位"
                />
                <button className="btn btn-sm" onClick={handleTurnJumpSubmit}>
                  定位
                </button>
              </div>
            )}

            <div className="filter-group" style={{ marginLeft: 'auto' }}>
              <span>每页</span>
              <select
                className="select"
                style={{ height: 26, fontSize: 12, padding: '0 6px' }}
                value={effectivePageSize}
                onChange={(e) => handlePageSizeChange(Number(e.target.value))}
                aria-label="每页展示事件条数"
              >
                {PAGE_SIZE_OPTIONS.map((size) => (
                  <option key={size} value={size}>
                    {size} 条/页
                  </option>
                ))}
              </select>
            </div>
          </div>

          {jumpNotice && (
            <div style={{ fontSize: 11.5, color: 'var(--accent)', display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
              <span>{jumpNotice}</span>
              <button
                className="btn btn-sm"
                style={{ padding: '1px 6px', fontSize: 11 }}
                onClick={() => setJumpNotice(null)}
              >
                关闭
              </button>
            </div>
          )}
        </div>
      )}

      <div className="pane-body" ref={paneBodyRef}>
        {showInitialLoading && <div className="empty-state">加载时间线...</div>}
        {!showInitialLoading && !activeTimeline && (
          <div className="empty-state">请在左侧选择一个会话查看轮次、请求与工具调用时间线</div>
        )}

        {activeTimeline && (
          <div>
            {activeTimeline.childSessions.length > 0 && (
              <div className="notice notice-info" style={{ marginBottom: 12 }}>
                <div style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: 6 }}>
                  <span>包含 {formatNumber(activeTimeline.childSessions.length)} 个关联子会话：</span>
                  {visibleChildSessions.map((cs) => (
                    <button
                      key={cs.id}
                      className="btn btn-sm"
                      onClick={() => onSelectSession(cs.id)}
                    >
                      {cs.externalId.slice(0, 14)}
                    </button>
                  ))}
                  {hiddenChildSessionsCount > 0 && (
                    <button
                      className="btn btn-sm"
                      onClick={() => setShowAllChildSessions(true)}
                    >
                      展开其余 {formatNumber(hiddenChildSessionsCount)} 个
                    </button>
                  )}
                  {showAllChildSessions && activeTimeline.childSessions.length > INITIAL_CHILD_SESSIONS_VISIBLE && (
                    <button
                      className="btn btn-sm"
                      onClick={() => setShowAllChildSessions(false)}
                    >
                      收起
                    </button>
                  )}
                </div>
              </div>
            )}

            {flatData.totalEvents === 0 && flatData.emptyTurns.length === 0 && (
              <div className="empty-state">当前会话暂无时间线事件记录</div>
            )}

            {renderGroups.map((group) => {
              const isPartial =
                group.firstOrdinalInGroup > 1 || group.lastOrdinalInGroup < group.totalInGroup;
              const isContinued = group.firstOrdinalInGroup > 1;

              if (group.turn) {
                const turn = group.turn;
                return (
                  <div key={group.key} className="turn-block">
                    <div className="turn-header" style={{ flexWrap: 'wrap', gap: 6 }}>
                      <span style={{ display: 'inline-flex', alignItems: 'center', flexWrap: 'wrap', gap: 6 }}>
                        <span>第 {turn.sequence} 轮</span>
                        <span style={{ fontWeight: 400, color: 'var(--text-muted)', fontSize: 11.5 }}>
                          划分依据：{turn.basis} · 状态：
                          {turn.status === 'unobserved_end' ? '未观察到结束' : turn.status}
                        </span>
                        {isPartial ? (
                          <span className="badge badge-info num">
                            {isContinued ? '跨页续接 · ' : '跨页 · '}第 {formatNumber(group.firstOrdinalInGroup)}–
                            {formatNumber(group.lastOrdinalInGroup)} / {formatNumber(group.totalInGroup)} 条
                          </span>
                        ) : (
                          <span className="badge badge-muted num">
                            {formatNumber(group.totalInGroup)} 条事件
                          </span>
                        )}
                      </span>
                      <span className="num" style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
                        {turn.startedAtUtc ? formatLocalTime(turn.startedAtUtc) : '无时间戳（按偏移排序）'}
                      </span>
                    </div>

                    {group.entries.map((entry) => renderEventRow(entry, false))}
                  </div>
                );
              }

              return (
                <div key={group.key} className="turn-block">
                  <div className="turn-header" style={{ flexWrap: 'wrap', gap: 6 }}>
                    <span style={{ display: 'inline-flex', alignItems: 'center', flexWrap: 'wrap', gap: 6 }}>
                      <span>会话级 / 未归属轮次事件 ({formatNumber(group.totalInGroup)})</span>
                      {isPartial && (
                        <span className="badge badge-info num">
                          {isContinued ? '跨页续接 · ' : '跨页 · '}第 {formatNumber(group.firstOrdinalInGroup)}–
                          {formatNumber(group.lastOrdinalInGroup)} / {formatNumber(group.totalInGroup)} 条
                        </span>
                      )}
                    </span>
                  </div>

                  {group.entries.map((entry) => renderEventRow(entry, true))}
                </div>
              );
            })}

            {safePage === 1 && flatData.emptyTurns.length > 0 && (
              <div className="notice notice-info" style={{ marginTop: 8 }}>
                <div>
                  另有 {formatNumber(flatData.emptyTurns.length)} 个无事件的空轮次标记：
                  {flatData.emptyTurns
                    .slice(0, 10)
                    .map((t) => `第 ${t.sequence} 轮 (${t.basis})`)
                    .join('、')}
                  {flatData.emptyTurns.length > 10 ? ' 等' : ''}
                </div>
              </div>
            )}
          </div>
        )}
      </div>

      {activeTimeline && flatData.totalEvents > 0 && (
        <div
          style={{
            padding: '8px 12px',
            borderTop: '1px solid var(--border)',
            background: 'var(--surface-subtle)',
            display: 'flex',
            justifyContent: 'space-between',
            alignItems: 'center',
            flexWrap: 'wrap',
            gap: 8,
            fontSize: 12,
            flexShrink: 0
          }}
        >
          <div style={{ display: 'flex', gap: 6 }}>
            <button
              className="btn btn-sm"
              disabled={safePage <= 1}
              onClick={() => goToPage(1)}
            >
              首页
            </button>
            <button
              className="btn btn-sm"
              disabled={safePage <= 1}
              onClick={() => goToPage(safePage - 1)}
            >
              上一页
            </button>
          </div>

          <span className="num" style={{ color: 'var(--text-muted)' }}>
            第 {formatNumber(safePage)} / {formatNumber(totalPages)} 页 · 第 {formatNumber(pageStartIndex + 1)}–
            {formatNumber(pageEndIndex)} / {formatNumber(flatData.totalEvents)} 条
          </span>

          <div style={{ display: 'flex', gap: 6 }}>
            <button
              className="btn btn-sm"
              disabled={safePage >= totalPages}
              onClick={() => goToPage(safePage + 1)}
            >
              下一页
            </button>
            <button
              className="btn btn-sm"
              disabled={safePage >= totalPages}
              onClick={() => goToPage(totalPages)}
            >
              末页
            </button>
          </div>
        </div>
      )}
    </>
  );
};
