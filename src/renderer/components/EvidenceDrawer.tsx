import React, { useEffect, useState } from 'react';
import { CONTEXT_CATEGORY_LABELS, DEFAULT_PREVIEW_BYTES, MAX_PREVIEW_BYTES } from '../../shared/constants';
import { formatBytes, formatLocalTime, formatMetric } from '../../shared/format';
import type { EvidenceDetailResponse } from '../../shared/types';
import { getBridge } from '../api/client';
import { AgentBadge, LinkBadge, QualityBadge } from './Badge';

interface EvidenceDrawerProps {
  eventId: string | null;
  overlay?: boolean;
  onClose?: () => void;
}

export const EvidenceDrawer: React.FC<EvidenceDrawerProps> = ({ eventId, overlay = false, onClose }) => {
  const [detail, setDetail] = useState<EvidenceDetailResponse | null>(null);
  const [loading, setLoading] = useState(false);
  const [loadingPreview, setLoadingPreview] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!eventId) {
      setDetail(null);
      setError(null);
      return;
    }
    let cancelled = false;
    setLoading(true);
    setError(null);
    getBridge()
      .readEvidence(eventId, false)
      .then((res) => {
        if (!cancelled) setDetail(res);
      })
      .catch((err) => {
        if (!cancelled) setError(err instanceof Error ? err.message : String(err));
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [eventId]);

  const handleLoadPreview = async (bytes: number) => {
    if (!eventId) return;
    setLoadingPreview(true);
    try {
      const res = await getBridge().readEvidence(eventId, true, bytes);
      setDetail(res);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoadingPreview(false);
    }
  };

  const inner = (
    <div className={overlay ? 'drawer-overlay-panel' : 'pane'}>
      <div className="pane-header" style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
        <div>
          <div style={{ fontWeight: 700, fontSize: 13.5 }}>来源证据抽屉</div>
          <div style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>默认不落库原文 · 点开按需脱敏回读</div>
        </div>
        {onClose && (
          <button className="btn btn-sm" onClick={onClose}>
            关闭
          </button>
        )}
      </div>

      <div className="pane-body">
        {!eventId && (
          <div className="empty-state">
            <div>在时间线或优化线索中点击任意事件，即可追溯其文件偏移、适配器版本、计算公式与脱敏正文。</div>
          </div>
        )}

        {loading && <div className="empty-state">正在读取证据元数据...</div>}
        {error && <div className="notice notice-err">{error}</div>}

        {detail && !loading && (
          <div className="stack" style={{ gap: 12 }}>
            <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6, alignItems: 'center' }}>
              <AgentBadge agent={detail.agent} />
              <QualityBadge quality={detail.quality} />
              <LinkBadge level={detail.linkLevel} />
              <span className="badge badge-muted">{detail.eventKind}</span>
            </div>

            <div className="card" style={{ padding: 12 }}>
              <div style={{ fontWeight: 600, marginBottom: 8, fontSize: 12.5 }}>源定位与元数据</div>
              <div style={{ display: 'grid', gridTemplateColumns: '92px 1fr', rowGap: 6, fontSize: 12 }}>
                <span style={{ color: 'var(--text-muted)' }}>源文件别名</span>
                <span className="mono" style={{ wordBreak: 'break-all' }}>
                  {detail.fileAlias}
                </span>
                <span style={{ color: 'var(--text-muted)' }}>文件代次</span>
                <span className="num">第 {detail.generation} 代</span>
                <span style={{ color: 'var(--text-muted)' }}>字节偏移</span>
                <span className="mono num">
                  offset {detail.offset} · 长度 {formatBytes(detail.byteLength)} · 序号 #{detail.ordinal}
                </span>
                <span style={{ color: 'var(--text-muted)' }}>事件时间</span>
                <span className="num">
                  {detail.occurredAtUtc ? formatLocalTime(detail.occurredAtUtc) : '—（缺少时间戳）'}
                </span>
                <span style={{ color: 'var(--text-muted)' }}>时间依据</span>
                <span>{detail.timeBasis}</span>
                <span style={{ color: 'var(--text-muted)' }}>适配器版本</span>
                <span className="mono">{detail.adapterVersion}</span>
              </div>
            </div>

            {detail.usage && (
              <div className="card" style={{ padding: 12 }}>
                <div style={{ display: 'flex', justifyContent: 'space-between', marginBottom: 8 }}>
                  <span style={{ fontWeight: 600, fontSize: 12.5 }}>用量计量与公式说明</span>
                  <span className={`badge ${detail.usage.counted ? 'badge-ok' : 'badge-muted'}`}>
                    {detail.usage.counted ? '已计入汇总' : '仅对账/不累加'}
                  </span>
                </div>
                <div style={{ display: 'grid', gridTemplateColumns: '1fr 1fr', gap: 8, fontSize: 12 }}>
                  <div>
                    <div style={{ color: 'var(--text-muted)' }}>原始输入</div>
                    <div className="num" style={{ fontWeight: 700 }}>
                      {formatMetric(detail.usage.metrics.input)}
                    </div>
                  </div>
                  <div>
                    <div style={{ color: 'var(--text-muted)' }}>缓存读取</div>
                    <div className="num" style={{ fontWeight: 700 }}>
                      {formatMetric(detail.usage.metrics.cacheRead)}
                    </div>
                  </div>
                  <div>
                    <div style={{ color: 'var(--text-muted)' }}>缓存写入</div>
                    <div className="num" style={{ fontWeight: 700 }}>
                      {formatMetric(detail.usage.metrics.cacheWrite)}
                    </div>
                  </div>
                  <div>
                    <div style={{ color: 'var(--text-muted)' }}>未缓存输入</div>
                    <div className="num" style={{ fontWeight: 700 }}>
                      {formatMetric(detail.usage.metrics.uncached)}
                    </div>
                  </div>
                  <div>
                    <div style={{ color: 'var(--text-muted)' }}>输出</div>
                    <div className="num" style={{ fontWeight: 700 }}>
                      {formatMetric(detail.usage.metrics.output)}
                    </div>
                  </div>
                  <div>
                    <div style={{ color: 'var(--text-muted)' }}>推理子项</div>
                    <div className="num" style={{ fontWeight: 700 }}>
                      {formatMetric(detail.usage.metrics.reasoning)}
                    </div>
                  </div>
                </div>
                <div style={{ marginTop: 8, fontSize: 11.5, color: 'var(--text-secondary)', background: '#f8fafc', padding: 8, borderRadius: 6 }}>
                  <div>语义口径：{detail.usage.semantics} · 作用域：{detail.usage.scope} · 模式：{detail.usage.mode}</div>
                  <div style={{ marginTop: 4 }}>{detail.usage.formulaNote}</div>
                </div>
              </div>
            )}

            {detail.contextItems.length > 0 && (
              <div className="card" style={{ padding: 12 }}>
                <div style={{ fontWeight: 600, marginBottom: 6, fontSize: 12.5 }}>可观测内容归类（仅元数据）</div>
                {detail.contextItems.map((ci, i) => (
                  <div
                    key={i}
                    style={{
                      display: 'flex',
                      justifyContent: 'space-between',
                      padding: '4px 0',
                      borderBottom: i === detail.contextItems.length - 1 ? 'none' : '1px solid #f1f5f9',
                      fontSize: 12
                    }}
                  >
                    <span>
                      {CONTEXT_CATEGORY_LABELS[ci.category] ?? ci.category}
                      {ci.truncated ? ' [已截断]' : ''}
                    </span>
                    <span className="num" style={{ color: 'var(--text-secondary)' }}>
                      {formatBytes(ci.lengthBytes)}
                      {ci.tokenEstimate !== null ? ` · ≈ ${ci.tokenEstimate} Token` : ''}
                    </span>
                  </div>
                ))}
              </div>
            )}

            <div className="card" style={{ padding: 12 }}>
              <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', marginBottom: 8 }}>
                <span style={{ fontWeight: 600, fontSize: 12.5 }}>按需脱敏正文回读</span>
                <div style={{ display: 'flex', gap: 6 }}>
                  <button
                    className="btn btn-sm btn-primary"
                    disabled={loadingPreview}
                    onClick={() => handleLoadPreview(DEFAULT_PREVIEW_BYTES)}
                  >
                    {loadingPreview ? '回读中...' : '回读 4 KiB'}
                  </button>
                  <button
                    className="btn btn-sm"
                    disabled={loadingPreview}
                    onClick={() => handleLoadPreview(MAX_PREVIEW_BYTES)}
                  >
                    上限 64 KiB
                  </button>
                </div>
              </div>

              {detail.preview.error && (
                <div className="notice notice-err">
                  <div>
                    <strong>[{detail.preview.error.code}]</strong> {detail.preview.error.message}
                  </div>
                </div>
              )}

              {detail.preview.loaded && detail.preview.redactedText !== null && (
                <div>
                  <div style={{ fontSize: 11.5, color: 'var(--text-muted)', marginBottom: 6 }}>
                    已读取 {formatBytes(detail.preview.previewBytes)}
                    {detail.preview.truncated ? '（超出预览长度已截断）' : ''} · 脱敏替换 {detail.preview.redactionCount} 处
                    {detail.preview.redactionTypes.length > 0
                      ? ` (${detail.preview.redactionTypes.join(', ')})`
                      : ''}
                    · 纯文本渲染
                  </div>
                  <pre className="preview-box">{detail.preview.redactedText}</pre>
                </div>
              )}

              {!detail.preview.loaded && !detail.preview.error && (
                <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
                  为保护隐私，正文未写入本地数据库。点击上方按钮仅从已授权且锚点校验通过的源定位按需读取并自动屏蔽密钥、邮箱与用户目录。
                </div>
              )}
            </div>
          </div>
        )}
      </div>
    </div>
  );

  if (overlay) {
    return (
      <div className="drawer-overlay-backdrop" onClick={onClose}>
        <div onClick={(e) => e.stopPropagation()}>{inner}</div>
      </div>
    );
  }
  return inner;
};
