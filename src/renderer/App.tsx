import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { APP_VERSION } from '../shared/constants';
import { formatBytes, getLocalTimezone } from '../shared/format';
import {
  currentLocalDayKey,
  msUntilNextLocalDay,
  rollQuickDatePresetFilter
} from '../shared/localDay';
import { createLatestRequestGate } from '../shared/overviewQueryGate';
import { withQueryTimezone } from '../shared/queryFilter';
import type {
  ExportReportKind,
  OverviewResponse,
  QueryFilter,
  ScanProgressEvent,
  SessionSortField,
  SortDirection
} from '../shared/types';
import { getBridge, isDesktopBridgeAvailable } from './api/client';
import { installTauriBridge, listenP1OpenTray } from './tauriBridge';
import { EvidenceDrawer } from './components/EvidenceDrawer';
import {
  BrandLogoIcon,
  ContextIcon,
  OverviewIcon,
  SessionsIcon,
  SourcesIcon,
  ToolsIcon,
  UsageIcon
} from './components/Icons';
import { BillingPage } from './pages/BillingPage';
import { ContextPage } from './pages/ContextPage';
import { ExperimentsPage } from './pages/ExperimentsPage';
import { HooksPage } from './pages/HooksPage';
import { OverviewPage } from './pages/OverviewPage';
import { SessionsPage } from './pages/SessionsPage';
import { SourcesDiagnosticsPage } from './pages/SourcesDiagnosticsPage';
import { ToolsSkillsPage } from './pages/ToolsSkillsPage';
import { TrayPage } from './pages/TrayPage';
import { UsagePage } from './pages/UsagePage';

type NavPage =
  | 'overview'
  | 'sessions'
  | 'usage'
  | 'context'
  | 'tools'
  | 'sources'
  | 'hooks'
  | 'billing'
  | 'experiments'
  | 'tray';

const PAGE_META: Record<NavPage, { title: string; subtitle: string }> = {
  overview: { title: '观测总览', subtitle: '三端覆盖率、可核对用量与分来源趋势' },
  sessions: { title: '会话与时间线', subtitle: '按轮次、模型请求与工具调用逐层追踪并回溯证据' },
  usage: { title: '用量分析', subtitle: '日/周/月聚合与分语义口径明细（未知不转为 0）' },
  context: { title: '上下文对比', subtitle: '同会话双响应净变化参考与内容归因边界检查' },
  tools: { title: '工具、文件与优化线索', subtitle: 'MCP / Shell 耗时与成功率、文件技能证据及可回溯建议' },
  sources: { title: '数据源与诊断', subtitle: '本地授权目录管理、能力矩阵、解析诊断与清理' },
  hooks: { title: 'Hook 辅助采集', subtitle: '可选增强，默认关闭。预览配置、健康检查与移除清单' },
  billing: { title: 'Cursor 账单导入', subtitle: 'CSV 预览、时区与口径确认，整批导入可撤销' },
  experiments: { title: '对照实验', subtitle: '同类任务分组对比中位数、差异与不可比原因' },
  tray: { title: '托盘与提醒', subtitle: '当前来源、更新时间与可用上下文占比，默认隐藏隐私字段' }
};

const HooksNavIcon: React.FC = () => (
  <svg width="17" height="17" viewBox="0 0 20 20" fill="none" aria-hidden="true">
    <path d="M7.2 4.2V8.4C7.2 10.4 8.8 12 10.8 12H13.4" stroke="currentColor" strokeWidth="1.55" strokeLinecap="round" />
    <circle cx="7.2" cy="3.4" r="1.5" stroke="currentColor" strokeWidth="1.45" />
    <circle cx="14.6" cy="12" r="1.5" stroke="currentColor" strokeWidth="1.45" />
    <path d="M12.4 15.6H16.6" stroke="currentColor" strokeWidth="1.55" strokeLinecap="round" />
  </svg>
);

const BillingNavIcon: React.FC = () => (
  <svg width="17" height="17" viewBox="0 0 20 20" fill="none" aria-hidden="true">
    <rect x="3.2" y="4.2" width="13.6" height="11.6" rx="1.8" stroke="currentColor" strokeWidth="1.55" />
    <path d="M3.2 8H16.8" stroke="currentColor" strokeWidth="1.55" />
    <path d="M6.4 11.4H10.2M6.4 13.8H13.4" stroke="currentColor" strokeWidth="1.45" strokeLinecap="round" />
  </svg>
);

const ExperimentsNavIcon: React.FC = () => (
  <svg width="17" height="17" viewBox="0 0 20 20" fill="none" aria-hidden="true">
    <path d="M7.2 3.4H12.8" stroke="currentColor" strokeWidth="1.55" strokeLinecap="round" />
    <path d="M8.2 3.4V8.1L4.6 15.1C4.2 15.9 4.8 16.8 5.7 16.8H14.3C15.2 16.8 15.8 15.9 15.4 15.1L11.8 8.1V3.4" stroke="currentColor" strokeWidth="1.55" strokeLinejoin="round" />
    <path d="M6.6 12.4H13.4" stroke="currentColor" strokeWidth="1.45" strokeLinecap="round" />
  </svg>
);

const TrayNavIcon: React.FC = () => (
  <svg width="17" height="17" viewBox="0 0 20 20" fill="none" aria-hidden="true">
    <rect x="3.2" y="4.4" width="13.6" height="9.2" rx="1.8" stroke="currentColor" strokeWidth="1.55" />
    <path d="M7.2 16.2H12.8" stroke="currentColor" strokeWidth="1.55" strokeLinecap="round" />
    <circle cx="14.4" cy="6.2" r="1.5" fill="currentColor" />
  </svg>
);

const LOCAL_DAY_WATCH_SLACK_MS = 40;
const LOCAL_DAY_WATCH_MAX_MS = 60 * 60 * 1000;

function buildOverviewFilterKey(filter: QueryFilter): string {
  const normalized = withQueryTimezone(filter);
  return JSON.stringify({
    agent: normalized.agent ?? 'all',
    sourceId: normalized.sourceId ?? 'all',
    projectKey: normalized.projectKey ?? 'all',
    model: normalized.model ?? 'all',
    status: normalized.status ?? 'all',
    startUtc: normalized.startUtc ?? null,
    endUtc: normalized.endUtc ?? null,
    timezone: normalized.timezone,
    includeUndated: Boolean(normalized.includeUndated),
    undatedOnly: Boolean(normalized.undatedOnly)
  });
}

export const App: React.FC = () => {
  const [page, setPage] = useState<NavPage>('overview');
  const [filter, setFilter] = useState<QueryFilter>({
    agent: 'all',
    sourceId: 'all',
    projectKey: 'all',
    model: 'all',
    status: 'all',
    startUtc: null,
    endUtc: null,
    timezone: getLocalTimezone(),
    undatedOnly: false,
    search: ''
  });
  const [sortBy, setSortBy] = useState<SessionSortField>('recent_activity');
  const [sortDir, setSortDir] = useState<SortDirection>('desc');

  const [overview, setOverview] = useState<OverviewResponse | null>(null);
  const [loadingOverview, setLoadingOverview] = useState(true);
  const [selectedSessionId, setSelectedSessionId] = useState<string | null>(null);
  const [selectedEventId, setSelectedEventId] = useState<string | null>(null);
  const [globalEvidenceEventId, setGlobalEvidenceEventId] = useState<string | null>(null);
  const [contextSessionId, setContextSessionId] = useState<string | null>(null);

  const [scanProgress, setScanProgress] = useState<ScanProgressEvent | null>(null);
  const [globalPaused, setGlobalPaused] = useState(false);
  const [issueCount, setIssueCount] = useState(0);
  const [toast, setToast] = useState<string | null>(null);
  const [refreshTick, setRefreshTick] = useState(0);
  const [overviewEpoch, setOverviewEpoch] = useState(0);
  const [overviewError, setOverviewError] = useState<string | null>(null);
  const [bridgeReady, setBridgeReady] = useState(() => isDesktopBridgeAvailable());
  const overviewGateRef = useRef(createLatestRequestGate());
  const filterRef = useRef(filter);
  filterRef.current = filter;
  const pageRef = useRef(page);
  pageRef.current = page;
  const previousPageRef = useRef(page);
  const overviewFilterKey = useMemo(() => buildOverviewFilterKey(filter), [filter]);
  const overviewFilterKeyRef = useRef(overviewFilterKey);
  const refreshTimerRef = useRef<number | null>(null);
  const localDayWatchRef = useRef<{ dayKey: string; checkedAtUtcMs: number }>({
    dayKey: currentLocalDayKey(filter.timezone),
    checkedAtUtcMs: Date.now()
  });

  const bumpOverviewRefresh = useCallback(() => {
    setOverviewEpoch((tick) => tick + 1);
  }, []);

  const scheduleRefresh = useCallback(() => {
    if (refreshTimerRef.current !== null) {
      window.clearTimeout(refreshTimerRef.current);
    }
    refreshTimerRef.current = window.setTimeout(() => {
      refreshTimerRef.current = null;
      setRefreshTick((tick) => tick + 1);
      if (pageRef.current === 'overview') {
        setOverviewEpoch((tick) => tick + 1);
      }
    }, 250);
  }, []);

  const refreshOverview = useCallback(() => {
    if (!bridgeReady) return;
    const requestSeq = overviewGateRef.current.next();
    const requestFilter = withQueryTimezone(filterRef.current);
    setLoadingOverview(true);
    const bridge = getBridge();
    Promise.allSettled([
      bridge.queryOverview(requestFilter),
      bridge.queryDiagnostics(),
      bridge.getGlobalPaused()
    ])
      .then(([overviewResult, diagnosticsResult, pausedResult]) => {
        if (!overviewGateRef.current.isCurrent(requestSeq)) {
          return;
        }
        const failures: string[] = [];
        if (overviewResult.status === 'fulfilled' && overviewResult.value && typeof overviewResult.value === 'object') {
          setOverview(overviewResult.value);
        } else {
          failures.push('总览查询失败');
        }
        if (
          diagnosticsResult.status === 'fulfilled' &&
          diagnosticsResult.value &&
          typeof diagnosticsResult.value.totalIssues === 'number'
        ) {
          setIssueCount(diagnosticsResult.value.totalIssues);
        } else {
          failures.push('诊断查询失败');
        }
        if (
          pausedResult.status === 'fulfilled' &&
          pausedResult.value &&
          typeof pausedResult.value.paused === 'boolean'
        ) {
          setGlobalPaused(pausedResult.value.paused);
        } else {
          failures.push('全局暂停状态读取失败');
        }
        setOverviewError(failures.length > 0 ? failures.join('；') : null);
      })
      .finally(() => {
        if (!overviewGateRef.current.isCurrent(requestSeq)) {
          return;
        }
        setLoadingOverview(false);
      });
  }, [bridgeReady]);

  useEffect(() => {
    if (bridgeReady) {
      return;
    }
    let attempts = 0;
    let timer: number | null = null;
    const tryInstall = (): void => {
      installTauriBridge();
      if (isDesktopBridgeAvailable()) {
        setBridgeReady(true);
        return;
      }
      attempts += 1;
      if (attempts < 20) {
        timer = window.setTimeout(tryInstall, 50);
      }
    };
    tryInstall();
    return () => {
      if (timer !== null) {
        window.clearTimeout(timer);
      }
    };
  }, [bridgeReady]);

  useEffect(() => {
    if (overviewFilterKeyRef.current !== overviewFilterKey) {
      overviewFilterKeyRef.current = overviewFilterKey;
      setOverview(null);
      setOverviewError(null);
    }
    refreshOverview();
  }, [overviewFilterKey, refreshOverview, overviewEpoch]);

  useEffect(() => {
    const previousPage = previousPageRef.current;
    previousPageRef.current = page;
    if (page === 'overview' && previousPage !== 'overview') {
      bumpOverviewRefresh();
    }
  }, [page, bumpOverviewRefresh]);

  const showToast = useCallback((msg: string) => {
    setToast(msg);
    window.setTimeout(() => {
      setToast((cur) => (cur === msg ? null : cur));
    }, 4500);
  }, []);

  useEffect(() => {
    if (!bridgeReady) return;
    const bridge = getBridge();
    const offScan = bridge.onScanProgress((ev) => {
      if (ev.status === 'completed' || ev.status === 'cancelled' || ev.status === 'error') {
        setScanProgress(null);
        scheduleRefresh();
        if (ev.status === 'cancelled') {
          showToast('扫描已取消，已保留已提交的增量游标。');
        } else if (ev.status === 'error' && ev.message) {
          showToast(`扫描中断：${ev.message}`);
        }
      } else {
        setScanProgress(ev);
      }
    });
    const offHealth = bridge.onSourceHealth(() => {
      scheduleRefresh();
    });
    const offInv = bridge.onViewInvalidated(() => {
      scheduleRefresh();
    });
    const offTray = listenP1OpenTray(() => {
      setPage('tray');
    });
    return () => {
      offScan();
      offHealth();
      offInv();
      offTray();
      if (refreshTimerRef.current !== null) {
        window.clearTimeout(refreshTimerRef.current);
        refreshTimerRef.current = null;
      }
    };
  }, [bridgeReady, scheduleRefresh, showToast]);

  const handleExport = async (format: 'csv' | 'json', reportKind: ExportReportKind = 'sessions') => {
    try {
      const defaultName =
        reportKind === 'daily_usage'
          ? `agentlens-daily-usage.${format}`
          : reportKind === 'tools'
            ? `agentlens-tools.${format}`
            : `agentlens-sessions.${format}`;
      const picked = await getBridge().pickExportPath(format, defaultName);
      if (picked.cancelled || !picked.targetFileToken) return;
      const res = await getBridge().exportReport({
        filter: withQueryTimezone(filter),
        format,
        reportKind,
        targetFileToken: picked.targetFileToken
      });
      const kindLabel =
        reportKind === 'daily_usage' ? '每日 Token 合计' : reportKind === 'tools' ? '工具统计' : '会话';
      const truncatedNote = res.truncated === true ? '。结果已截断，仅包含上限内的记录' : '';
      showToast(
        `已导出 ${res.exportedRows} 行${kindLabel}脱敏 ${format.toUpperCase()} 至 ${res.outputPathAlias}${truncatedNote}`
      );
    } catch (err) {
      showToast(`导出失败：${err instanceof Error ? err.message : String(err)}`);
    }
  };

  const handleFilterChange = useCallback((next: QueryFilter) => {
    setFilter(withQueryTimezone(next));
  }, []);

  const handleManualRefresh = useCallback(() => {
    setRefreshTick((tick) => tick + 1);
    bumpOverviewRefresh();
  }, [bumpOverviewRefresh]);

  useEffect(() => {
    const timezone = filter.timezone?.trim() || getLocalTimezone();
    let timer: number | null = null;
    localDayWatchRef.current = {
      dayKey: currentLocalDayKey(timezone),
      checkedAtUtcMs: Date.now()
    };
    const inspectLocalDay = (): void => {
      if (timer !== null) {
        window.clearTimeout(timer);
        timer = null;
      }
      const nowUtcMs = Date.now();
      const nextDayKey = currentLocalDayKey(timezone, nowUtcMs);
      const previous = localDayWatchRef.current;
      if (nextDayKey && previous.dayKey && nextDayKey !== previous.dayKey) {
        const rolled = rollQuickDatePresetFilter(filterRef.current, previous.checkedAtUtcMs, nowUtcMs, timezone);
        const didRollFilter =
          rolled.startUtc !== filterRef.current.startUtc ||
          rolled.endUtc !== filterRef.current.endUtc ||
          Boolean(rolled.undatedOnly) !== Boolean(filterRef.current.undatedOnly);
        if (didRollFilter) {
          setFilter(withQueryTimezone(rolled));
        }
        setRefreshTick((tick) => tick + 1);
        if (pageRef.current === 'overview' && !didRollFilter) {
          bumpOverviewRefresh();
        }
      }
      localDayWatchRef.current = {
        dayKey: nextDayKey || previous.dayKey,
        checkedAtUtcMs: nowUtcMs
      };
      const waitMs = Math.min(msUntilNextLocalDay(nowUtcMs, timezone) + LOCAL_DAY_WATCH_SLACK_MS, LOCAL_DAY_WATCH_MAX_MS);
      timer = window.setTimeout(inspectLocalDay, waitMs);
    };
    const onVisible = (): void => {
      if (document.visibilityState === 'visible') {
        inspectLocalDay();
      }
    };
    inspectLocalDay();
    window.addEventListener('focus', inspectLocalDay);
    document.addEventListener('visibilitychange', onVisible);
    return () => {
      if (timer !== null) {
        window.clearTimeout(timer);
      }
      window.removeEventListener('focus', inspectLocalDay);
      document.removeEventListener('visibilitychange', onVisible);
    };
  }, [bumpOverviewRefresh, filter.timezone]);

  const handleToggleGlobalPause = async () => {
    const res = await getBridge().setGlobalPaused(!globalPaused);
    setGlobalPaused(res.paused);
    showToast(res.paused ? '已全局暂停增量文件监听' : '已恢复活跃数据源的增量文件监听');
  };

  if (!bridgeReady) {
    return (
      <div style={{ maxWidth: 640, margin: '80px auto', padding: 28 }} className="card">
        <div style={{ display: 'flex', alignItems: 'center', gap: 12, marginBottom: 14 }}>
          <BrandLogoIcon size={34} />
          <div>
            <h2 style={{ margin: 0 }}>AgentLens 桌面端</h2>
            <div style={{ fontSize: 12.5, color: 'var(--text-muted)' }}>需要通过安全 IPC 运行于 Tauri 桌面窗口中</div>
          </div>
        </div>
        <p style={{ color: 'var(--text-secondary)' }}>
          当前页面在普通浏览器中打开，无法访问本地 SQLite 引擎与受限文件授权接口。请在项目根目录执行{' '}
          <code className="mono">npm.cmd start</code> 启动完整桌面端应用。
        </p>
      </div>
    );
  }

  const projects = overview && Array.isArray(overview.availableProjects) ? overview.availableProjects : [];
  const models = overview && Array.isArray(overview.availableModels) ? overview.availableModels : [];

  return (
    <div className="app-shell">
      {/* Deep Navy Sidebar */}
      <aside className="sidebar">
        <div className="sidebar-brand">
          <BrandLogoIcon size={32} />
          <div className="brand-text">
            <div className="brand-title">AgentLens</div>
            <div className="brand-subtitle">AI Agent 本地观测分析</div>
          </div>
        </div>

        <nav className="sidebar-nav" aria-label="主导航">
          <div className="nav-section-label">观测视图</div>
          <button className={`nav-item ${page === 'overview' ? 'active' : ''}`} onClick={() => setPage('overview')}>
            <OverviewIcon />
            <span className="nav-label">总览</span>
          </button>
          <button className={`nav-item ${page === 'sessions' ? 'active' : ''}`} onClick={() => setPage('sessions')}>
            <SessionsIcon />
            <span className="nav-label">会话与时间线</span>
            {overview && overview.totalSessions > 0 && (
              <span className="nav-badge num">{overview.totalSessions}</span>
            )}
          </button>
          <button className={`nav-item ${page === 'usage' ? 'active' : ''}`} onClick={() => setPage('usage')}>
            <UsageIcon />
            <span className="nav-label">用量分析</span>
          </button>
          <button className={`nav-item ${page === 'context' ? 'active' : ''}`} onClick={() => setPage('context')}>
            <ContextIcon />
            <span className="nav-label">上下文对比</span>
          </button>
          <button className={`nav-item ${page === 'tools' ? 'active' : ''}`} onClick={() => setPage('tools')}>
            <ToolsIcon />
            <span className="nav-label">工具与技能</span>
          </button>

          <div className="nav-section-label" style={{ marginTop: 10 }}>
            采集与治理
          </div>
          <button className={`nav-item ${page === 'sources' ? 'active' : ''}`} onClick={() => setPage('sources')}>
            <SourcesIcon />
            <span className="nav-label">数据源与诊断</span>
            {issueCount > 0 && <span className="nav-badge warn num">{issueCount}</span>}
          </button>

          <div className="nav-section-label" style={{ marginTop: 10 }}>
            可选增强
          </div>
          <button className={`nav-item ${page === 'hooks' ? 'active' : ''}`} onClick={() => setPage('hooks')}>
            <HooksNavIcon />
            <span className="nav-label">Hook 辅助采集</span>
          </button>
          <button className={`nav-item ${page === 'billing' ? 'active' : ''}`} onClick={() => setPage('billing')}>
            <BillingNavIcon />
            <span className="nav-label">账单导入</span>
          </button>
          <button className={`nav-item ${page === 'experiments' ? 'active' : ''}`} onClick={() => setPage('experiments')}>
            <ExperimentsNavIcon />
            <span className="nav-label">对照实验</span>
          </button>
          <button className={`nav-item ${page === 'tray' ? 'active' : ''}`} onClick={() => setPage('tray')}>
            <TrayNavIcon />
            <span className="nav-label">托盘与提醒</span>
          </button>
        </nav>

        <div className="sidebar-footer">
          <div className="status-pill-dark">
            <span className={`dot ${globalPaused ? 'paused' : overview && overview.activeSourceCount > 0 ? 'ok' : 'idle'}`} />
            <span>
              {globalPaused
                ? '全局已暂停采集'
                : overview && overview.activeSourceCount > 0
                  ? `活跃来源 ${overview.activeSourceCount} / ${overview.totalSourceCount}`
                  : '等待授权目录'}
            </span>
          </div>
          <div className="offline-tag">
            <span>离线模式 · 零遥测</span>
            <span className="mono">V{APP_VERSION}</span>
          </div>
        </div>
      </aside>

      {/* Bright Clean Content Area */}
      <div className="main-area">
        <header className="topbar">
          <div className="topbar-left">
            <h1 className="page-title">{PAGE_META[page].title}</h1>
            <span className="page-subtitle">{PAGE_META[page].subtitle}</span>
          </div>
          <div className="topbar-actions">
            <button className="btn btn-sm" onClick={handleToggleGlobalPause}>
              {globalPaused ? '恢复全局监听' : '暂停全局监听'}
            </button>
            <button className="btn btn-sm btn-primary" onClick={handleManualRefresh}>
              刷新视图
            </button>
          </div>
        </header>

        <main className="content-scroll">
          {toast && (
            <div className="notice notice-info" style={{ marginBottom: 14 }}>
              {toast}
            </div>
          )}

          {overviewError && (
            <div className="notice notice-err" style={{ marginBottom: 14 }}>
              {overviewError}
            </div>
          )}

          {scanProgress && (
            <div className="progress-banner">
              <div>
                <strong>{scanProgress.status === 'paused' ? '增量索引已暂停：' : '正在增量索引：'}</strong>
                已扫描 {scanProgress.scannedFiles} / {scanProgress.totalFiles} 个文件 · 读取{' '}
                {formatBytes(scanProgress.bytesRead)} · 新增事件 {scanProgress.eventsIngested} · 异常{' '}
                {scanProgress.errorCount}
                {scanProgress.currentFileAlias ? ` (${scanProgress.currentFileAlias})` : ''}
              </div>
              <div style={{ display: 'flex', gap: 6 }}>
                <button
                  className="btn btn-sm"
                  onClick={() =>
                    getBridge().controlJob(
                      scanProgress.jobId,
                      scanProgress.status === 'paused' ? 'resume' : 'pause'
                    )
                  }
                >
                  {scanProgress.status === 'paused' ? '继续扫描' : '暂停扫描'}
                </button>
                <button
                  className="btn btn-sm"
                  onClick={() => getBridge().controlJob(scanProgress.jobId, 'cancel')}
                >
                  取消扫描
                </button>
              </div>
            </div>
          )}

          {page === 'overview' && overviewError && !overview && !loadingOverview ? (
            <div className="empty-state">总览数据未能加载，未使用占位统计。</div>
          ) : null}

          {page === 'overview' && !(overviewError && !overview && !loadingOverview) && (
            <OverviewPage
              data={overview}
              loading={loadingOverview}
              filter={filter}
              onFilterChange={handleFilterChange}
              onNavigateSessions={(patch, sesId) => {
                if (patch) setFilter((prev) => withQueryTimezone({ ...prev, ...patch }));
                if (sesId) setSelectedSessionId(sesId);
                setPage('sessions');
              }}
              onNavigateUsage={() => setPage('usage')}
              onNavigateSources={() => setPage('sources')}
              onExport={(format) => {
                void handleExport(format, 'sessions');
              }}
              onRefresh={handleManualRefresh}
            />
          )}

          {page === 'sessions' && (
            <SessionsPage
              filter={filter}
              onFilterChange={handleFilterChange}
              projects={projects}
              models={models}
              selectedSessionId={selectedSessionId}
              onSelectSession={setSelectedSessionId}
              selectedEventId={selectedEventId}
              onSelectEvent={setSelectedEventId}
              sortBy={sortBy}
              sortDir={sortDir}
              onSortChange={(sb, sd) => {
                setSortBy(sb);
                setSortDir(sd);
              }}
              onOpenContextCompare={(sid) => {
                setContextSessionId(sid);
                setPage('context');
              }}
              onExport={(format) => {
                void handleExport(format, 'sessions');
              }}
              refreshTick={refreshTick}
            />
          )}

          {page === 'usage' && (
            <UsagePage
              filter={filter}
              onFilterChange={handleFilterChange}
              projects={projects}
              models={models}
              onJumpEvidence={(evId) => setGlobalEvidenceEventId(evId)}
              onExport={(format) => {
                void handleExport(format, 'daily_usage');
              }}
              refreshTick={refreshTick}
            />
          )}

          {page === 'context' && (
            <ContextPage
              filter={filter}
              initialSessionId={contextSessionId ?? selectedSessionId}
              onJumpEvidence={(evId) => setGlobalEvidenceEventId(evId)}
              refreshTick={refreshTick}
            />
          )}

          {page === 'tools' && (
            <ToolsSkillsPage
              filter={filter}
              onFilterChange={handleFilterChange}
              projects={projects}
              models={models}
              onJumpEvidence={(evId) => setGlobalEvidenceEventId(evId)}
              onExport={(format) => {
                void handleExport(format, 'tools');
              }}
              refreshTick={refreshTick}
            />
          )}

          {page === 'sources' && (
            <SourcesDiagnosticsPage
              refreshTick={refreshTick}
              onChanged={handleManualRefresh}
            />
          )}

          {page === 'hooks' && <HooksPage />}
          {page === 'billing' && <BillingPage />}
          {page === 'experiments' && <ExperimentsPage />}
          {page === 'tray' && <TrayPage />}
        </main>
      </div>

      {/* Global slide-over evidence drawer when jumping from Usage / Context / Tools / Clues */}
      {globalEvidenceEventId && (
        <EvidenceDrawer
          eventId={globalEvidenceEventId}
          overlay
          onClose={() => setGlobalEvidenceEventId(null)}
        />
      )}
    </div>
  );
};
