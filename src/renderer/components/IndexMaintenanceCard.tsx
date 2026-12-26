import React, { useCallback, useEffect, useState } from 'react';
import { formatBytes, formatDurationMs, formatNumber } from '../../shared/format';
import {
  queryIndexStorage,
  vacuumIndex,
  type IndexStorageStats,
  type VacuumIndexResult
} from '../api/maintenance';

interface IndexMaintenanceCardProps {
  refreshTick: number;
}

export const IndexMaintenanceCard: React.FC<IndexMaintenanceCardProps> = ({ refreshTick }) => {
  const [stats, setStats] = useState<IndexStorageStats | null>(null);
  const [busy, setBusy] = useState<boolean>(false);
  const [confirmOpen, setConfirmOpen] = useState<boolean>(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const loadStats = useCallback(() => {
    queryIndexStorage()
      .then((next) => {
        setStats(next);
        setError(null);
      })
      .catch((err) => setError(err instanceof Error ? err.message : String(err)));
  }, []);

  useEffect(() => {
    loadStats();
  }, [loadStats, refreshTick]);

  const handleVacuum = async (): Promise<void> => {
    setBusy(true);
    setError(null);
    try {
      const result: VacuumIndexResult = await vacuumIndex();
      setConfirmOpen(false);
      setStats(result.after);
      setNotice(
        `压缩完成：耗时 ${formatDurationMs(result.durationMs)}，占用从 ${formatBytes(result.before.totalBytes)} 降至 ${formatBytes(result.after.totalBytes)}，回收 ${formatBytes(result.reclaimedBytes)}。索引数据已保留（来源 ${formatNumber(result.sourceCount)} · 会话 ${formatNumber(result.sessionCount)} · 事件 ${formatNumber(result.eventCount)}）。`
      );
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="card">
      <div className="card-header">
        <div>
          <h3 className="card-title">本地索引占用与压缩</h3>
          <div className="card-subtitle">
            仅统计本应用索引库与 WAL 文件体积；压缩需手动确认，不会删除会话、事件或客户端原始日志
          </div>
        </div>
        <button className="btn btn-sm" disabled={busy} onClick={loadStats}>
          刷新占用
        </button>
      </div>

      {notice && <div className="notice notice-info">{notice}</div>}
      {error && <div className="notice notice-err">{error}</div>}

      {!stats ? (
        <div className="empty-state">正在读取本地索引占用…</div>
      ) : (
        <>
          <div className="kpi-grid" style={{ gridTemplateColumns: 'repeat(4, minmax(0, 1fr))' }}>
            <div className="kpi-card">
              <div className="kpi-top">
                <span className="kpi-label">索引库文件</span>
              </div>
              <div className="kpi-value num">{formatBytes(stats.indexBytes)}</div>
              <div className="kpi-foot">
                {formatNumber(stats.pageCount)} 页 · {formatBytes(stats.pageSize)} / 页
              </div>
            </div>
            <div className="kpi-card">
              <div className="kpi-top">
                <span className="kpi-label">WAL 日志</span>
              </div>
              <div className="kpi-value num">{formatBytes(stats.walBytes)}</div>
              <div className="kpi-foot">日志模式 {stats.journalMode || '—'}</div>
            </div>
            <div className="kpi-card">
              <div className="kpi-top">
                <span className="kpi-label">合计占用</span>
              </div>
              <div className="kpi-value num">{formatBytes(stats.totalBytes)}</div>
              <div className="kpi-foot">含 WAL 与共享内存文件 {formatBytes(stats.shmBytes)}</div>
            </div>
            <div className="kpi-card">
              <div className="kpi-top">
                <span className="kpi-label">可回收空间</span>
              </div>
              <div className="kpi-value num">{formatBytes(stats.reclaimableBytes)}</div>
              <div className="kpi-foot">空闲页 {formatNumber(stats.freelistCount)}</div>
            </div>
          </div>

          <div style={{ fontSize: 12.5, color: 'var(--text-secondary)', marginBottom: 12 }}>
            当前磁盘可用 {stats.availableDiskBytes === null ? '未知' : formatBytes(stats.availableDiskBytes)}
            {stats.scanRecentlyActive ? ' · 检测到最近仍有扫描写入，压缩会等待或安全取消' : ''}
          </div>

          {!confirmOpen ? (
            <button className="btn" disabled={busy} onClick={() => setConfirmOpen(true)}>
              压缩本地索引...
            </button>
          ) : (
            <div className="notice notice-warn" style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
              <span style={{ fontSize: 12, fontWeight: 600 }}>
                确认执行 SQLite VACUUM？过程可能持续数十秒，需要足够磁盘空间，且不会删除任何用户数据。
              </span>
              <button className="btn btn-sm btn-primary" disabled={busy} onClick={() => void handleVacuum()}>
                {busy ? '压缩中...' : '确认压缩'}
              </button>
              <button className="btn btn-sm" disabled={busy} onClick={() => setConfirmOpen(false)}>
                取消
              </button>
            </div>
          )}
        </>
      )}
    </div>
  );
};
