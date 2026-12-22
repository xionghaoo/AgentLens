import React, { useCallback, useEffect, useState } from 'react';
import { p1 } from '../api/p1';

interface TrayPreview {
  tooltip: string;
  menuSource: string;
  menuUpdated: string;
  menuContext: string;
  privacyNote: string;
}

interface TraySnapshot {
  sourceCount: number;
  currentAgent: string | null;
  currentAgentLabel: string;
  currentSourceState: string | null;
  lastUpdatedUtc: string | null;
  lastUpdatedLocal: string;
  latestInput: number | null;
  contextCapacity: number | null;
  occupancyRatio: number | null;
  occupancyLabel: string;
  occupancyReason: string;
  occupancyKnown: boolean;
}

interface TrayState {
  enabled: boolean;
  closeToTray: boolean;
  notifyEnabled: boolean;
  notifyThresholdPercent: number;
  ingestPaused: boolean;
  preview: TrayPreview;
  snapshot: TraySnapshot;
  enableSteps: string[];
  platformHint: string;
}

interface TauriEventApi {
  listen: <T>(event: string, handler: (event: { payload: T }) => void) => Promise<() => void>;
}

function getTauriEventApi(): TauriEventApi | undefined {
  const runtime = window as Window & {
    __TAURI__?: {
      event?: TauriEventApi;
    };
  };
  return runtime.__TAURI__?.event;
}

const REFRESH_MS = 5000;

function readErrorMessage(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

function isTrayState(value: unknown): value is TrayState {
  if (!value || typeof value !== 'object') {
    return false;
  }
  const record = value as Record<string, unknown>;
  return (
    typeof record.enabled === 'boolean' &&
    typeof record.closeToTray === 'boolean' &&
    typeof record.notifyEnabled === 'boolean' &&
    typeof record.notifyThresholdPercent === 'number' &&
    typeof record.ingestPaused === 'boolean' &&
    !!record.preview &&
    !!record.snapshot &&
    Array.isArray(record.enableSteps)
  );
}

export const TrayPage: React.FC = () => {
  const [state, setState] = useState<TrayState | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [thresholdDraft, setThresholdDraft] = useState<string>('80');

  const applyState = useCallback((next: TrayState) => {
    setState(next);
    setThresholdDraft(String(next.notifyThresholdPercent));
  }, []);

  const load = useCallback(async () => {
    try {
      const next = await p1<TrayState>('tray', 'get_state');
      if (!isTrayState(next)) {
        throw new Error('托盘状态返回不完整，未使用占位数据。');
      }
      applyState(next);
      setError(null);
    } catch (err) {
      setError(readErrorMessage(err));
    }
  }, [applyState]);

  useEffect(() => {
    void load();
    const timer = window.setInterval(() => {
      void load();
    }, REFRESH_MS);
    return () => {
      window.clearInterval(timer);
    };
  }, [load]);

  useEffect(() => {
    const api = getTauriEventApi();
    if (!api) {
      return;
    }
    let disposed = false;
    let unlisten: (() => void) | undefined;
    void api
      .listen('p1_open_tray', () => {
        void load();
      })
      .then((dispose) => {
        if (disposed) {
          dispose();
          return;
        }
        unlisten = dispose;
      });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [load]);

  const runAction = async (action: string, payload: Record<string, unknown> | undefined, okText: string) => {
    setBusy(action);
    setNotice(null);
    try {
      const next = await p1<TrayState>('tray', action, payload);
      if (!isTrayState(next) && action !== 'quit_app') {
        throw new Error('托盘操作返回不完整，未使用占位数据。');
      }
      if (isTrayState(next)) {
        applyState(next);
      }
      setError(null);
      setNotice(okText);
    } catch (err) {
      setError(readErrorMessage(err));
    } finally {
      setBusy(null);
    }
  };

  const snapshot = state?.snapshot;
  const preview = state?.preview;

  return (
    <div>
      <div className="notice notice-info" style={{ marginBottom: 14 }}>
        托盘为 P1 可选能力，默认关闭。启用后可在无主窗口时查看当前来源、最后更新时间和可信上下文占比。
      </div>

      {error && (
        <div className="notice notice-err" style={{ marginBottom: 14 }}>
          {error}
        </div>
      )}
      {notice && (
        <div className="notice notice-info" style={{ marginBottom: 14 }}>
          {notice}
        </div>
      )}

      <div className="card" style={{ marginBottom: 14 }}>
        <div className="card-header">
          <div>
            <h2 className="card-title">启用步骤</h2>
            <div className="card-subtitle">{state?.platformHint ?? '正在读取托盘平台信息…'}</div>
          </div>
        </div>
        {state ? (
          <ol style={{ margin: 0, paddingLeft: 18, color: 'var(--text-secondary)', fontSize: 12.5, lineHeight: 1.7 }}>
            {state.enableSteps.map((step) => (
              <li key={step}>{step}</li>
            ))}
          </ol>
        ) : (
          <div className="empty-state">尚未取得托盘启用说明，未展示模拟步骤。</div>
        )}
      </div>

      <div className="kpi-grid">
        <div className="kpi-card">
          <div className="kpi-label">当前来源</div>
          <div className="kpi-value" style={{ fontSize: 20 }}>
            {snapshot ? snapshot.currentAgentLabel : '—'}
          </div>
          <div className="kpi-label">{snapshot?.currentSourceState ? `状态 ${snapshot.currentSourceState}` : '等待真实索引'}</div>
        </div>
        <div className="kpi-card">
          <div className="kpi-label">最后更新</div>
          <div className="kpi-value" style={{ fontSize: 18 }}>
            {snapshot ? snapshot.lastUpdatedLocal : '—'}
          </div>
          <div className="kpi-label">来自当前来源的成功或扫描时间</div>
        </div>
        <div className="kpi-card">
          <div className="kpi-label">上下文占比</div>
          <div className="kpi-value" style={{ fontSize: 20 }}>
            {snapshot ? snapshot.occupancyLabel : '—'}
          </div>
          <div className="kpi-label">{snapshot?.occupancyReason ?? '未知不估算'}</div>
        </div>
        <div className="kpi-card">
          <div className="kpi-label">采集状态</div>
          <div className="kpi-value" style={{ fontSize: 20 }}>
            {state ? (state.ingestPaused ? '已暂停' : '监听中') : '—'}
          </div>
          <div className="kpi-label">{snapshot ? `已授权来源 ${snapshot.sourceCount}` : '等待查询'}</div>
        </div>
      </div>

      <div className="card" style={{ marginBottom: 14 }}>
        <div className="card-header">
          <div>
            <h2 className="card-title">托盘预览</h2>
            <div className="card-subtitle">预览内容来自后端实时快照，不含提示词、项目路径或文件名</div>
          </div>
          <button className="btn btn-sm" disabled={busy !== null} onClick={() => void load()}>
            刷新预览
          </button>
        </div>
        {preview ? (
          <div className="preview-box">
            {`${preview.tooltip}\n${preview.menuSource}\n${preview.menuUpdated}\n${preview.menuContext}\n${preview.privacyNote}`}
          </div>
        ) : (
          <div className="empty-state">预览尚未从本地索引生成。</div>
        )}
      </div>

      <div className="card" style={{ marginBottom: 14 }}>
        <div className="card-header">
          <div>
            <h2 className="card-title">独立开关</h2>
            <div className="card-subtitle">托盘、关闭到托盘与主动提醒分别持久保存，默认全部关闭</div>
          </div>
        </div>
        <div style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
          <label style={{ display: 'flex', alignItems: 'center', gap: 8, fontSize: 13 }}>
            <input
              type="checkbox"
              checked={state?.enabled ?? false}
              disabled={!state || busy !== null}
              onChange={(event) =>
                void runAction(
                  'set_enabled',
                  { enabled: event.target.checked },
                  event.target.checked ? '已启用系统托盘。' : '已关闭系统托盘。'
                )
              }
            />
            启用系统托盘 / 菜单栏
          </label>
          <label style={{ display: 'flex', alignItems: 'center', gap: 8, fontSize: 13 }}>
            <input
              type="checkbox"
              checked={state?.closeToTray ?? false}
              disabled={!state?.enabled || busy !== null}
              onChange={(event) =>
                void runAction(
                  'set_close_to_tray',
                  { enabled: event.target.checked },
                  event.target.checked ? '关闭主窗口时将隐藏到托盘。' : '关闭主窗口时将退出或按系统默认处理。'
                )
              }
            />
            关闭窗口时隐藏到托盘
          </label>
          <label style={{ display: 'flex', alignItems: 'center', gap: 8, fontSize: 13 }}>
            <input
              type="checkbox"
              checked={state?.notifyEnabled ?? false}
              disabled={!state || busy !== null}
              onChange={(event) =>
                void runAction(
                  'set_notify_enabled',
                  { enabled: event.target.checked },
                  event.target.checked ? '已开启主动提醒。' : '已关闭主动提醒。'
                )
              }
            />
            主动提醒（系统通知，独立开关）
          </label>
          <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
            <span style={{ fontSize: 12.5, color: 'var(--text-secondary)' }}>提醒阈值（可信占比 %）</span>
            <input
              className="input"
              style={{ width: 88 }}
              value={thresholdDraft}
              disabled={!state || busy !== null}
              onChange={(event) => setThresholdDraft(event.target.value)}
            />
            <button
              className="btn btn-sm"
              disabled={!state || busy !== null}
              onClick={() => {
                const parsed = Number(thresholdDraft);
                if (!Number.isFinite(parsed)) {
                  setError('阈值必须是数字。');
                  return;
                }
                void runAction('set_notify_threshold', { thresholdPercent: parsed }, '已更新提醒阈值。');
              }}
            >
              保存阈值
            </button>
          </div>
        </div>
      </div>

      <div className="card">
        <div className="card-header">
          <div>
            <h2 className="card-title">无窗口操作</h2>
            <div className="card-subtitle">这些操作与托盘菜单一致，主窗口隐藏后仍可由托盘完成</div>
          </div>
        </div>
        <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
          <button
            className="btn btn-sm"
            disabled={!state || busy !== null}
            onClick={() =>
              void runAction(
                'set_ingest_paused',
                { paused: !(state?.ingestPaused ?? false) },
                state?.ingestPaused ? '已恢复采集。' : '已暂停采集。'
              )
            }
          >
            {state?.ingestPaused ? '恢复采集' : '暂停采集'}
          </button>
          <button
            className="btn btn-sm"
            disabled={!state?.enabled || busy !== null}
            onClick={() => void runAction('hide_main_window', undefined, '主窗口已隐藏。')}
          >
            隐藏主窗口
          </button>
          <button
            className="btn btn-sm"
            disabled={busy !== null}
            onClick={() => void runAction('show_main_window', undefined, '主窗口已显示。')}
          >
            显示主窗口
          </button>
          <button
            className="btn btn-sm btn-danger"
            disabled={busy !== null}
            onClick={() => void runAction('quit_app', undefined, '正在完全退出。')}
          >
            完全退出
          </button>
        </div>
        <div className="notice notice-warn" style={{ marginTop: 14 }}>
          不同模型的上下文容量不可直接比较。缺少同一条用量事实中的输入或容量时，占比保持「未知」，不会填入估算值。
        </div>
      </div>
    </div>
  );
};
