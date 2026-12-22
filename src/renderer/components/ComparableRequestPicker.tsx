import React, { useDeferredValue, useEffect, useMemo, useState } from 'react';
import { formatLocalTime, formatNumber } from '../../shared/format';
import type { SessionTimelineResponse } from '../../shared/types';

export type ComparableRequestItem = SessionTimelineResponse['comparableRequests'][number];

const REQUEST_PAGE_SIZE = 50;

interface ComparableRequestPickerProps {
  sessionId: string;
  requests: ComparableRequestItem[];
  fromEventId: string;
  toEventId: string;
  onChangeFrom: (eventId: string) => void;
  onChangeTo: (eventId: string) => void;
  onChangePair: (fromEventId: string, toEventId: string) => void;
}

export const ComparableRequestPicker: React.FC<ComparableRequestPickerProps> = ({
  sessionId,
  requests,
  fromEventId,
  toEventId,
  onChangeFrom,
  onChangeTo,
  onChangePair
}) => {
  const [searchText, setSearchText] = useState<string>('');
  const [modelFilter, setModelFilter] = useState<string>('all');
  const [listPage, setListPage] = useState<number>(1);
  const [pageJumpInput, setPageJumpInput] = useState<string>('1');
  const [fromIndexInput, setFromIndexInput] = useState<string>('');
  const [toIndexInput, setToIndexInput] = useState<string>('');
  const [pickerHint, setPickerHint] = useState<string | null>(null);
  const [listExpanded, setListExpanded] = useState<boolean>(true);

  const deferredSearch = useDeferredValue(searchText);
  const total = requests.length;

  // Reset search, filter, and page state whenever switching sessions
  useEffect(() => {
    setSearchText('');
    setModelFilter('all');
    setListPage(1);
    setPageJumpInput('1');
    setPickerHint(null);
  }, [sessionId]);

  const indexByEventId = useMemo(() => {
    const map = new Map<string, number>();
    for (let i = 0; i < requests.length; i++) {
      map.set(requests[i].eventId, i);
    }
    return map;
  }, [requests]);

  const availableModels = useMemo(() => {
    const set = new Set<string>();
    for (let i = 0; i < requests.length; i++) {
      const m = requests[i].model;
      if (m) set.add(m);
    }
    return Array.from(set).sort();
  }, [requests]);

  const fromIndex = fromEventId ? (indexByEventId.get(fromEventId) ?? -1) : -1;
  const toIndex = toEventId ? (indexByEventId.get(toEventId) ?? -1) : -1;
  const fromItem = fromIndex >= 0 ? requests[fromIndex] : null;
  const toItem = toIndex >= 0 ? requests[toIndex] : null;

  useEffect(() => {
    setFromIndexInput(fromIndex >= 0 ? String(fromIndex + 1) : '');
  }, [fromIndex]);

  useEffect(() => {
    setToIndexInput(toIndex >= 0 ? String(toIndex + 1) : '');
  }, [toIndex]);

  const normalizedQuery = deferredSearch.trim().toLowerCase();
  const isUnfiltered = normalizedQuery === '' && modelFilter === 'all';

  // Reset to page 1 when search or model filter changes
  useEffect(() => {
    setListPage(1);
    setPageJumpInput('1');
  }, [normalizedQuery, modelFilter]);

  const filteredIndices = useMemo<number[] | null>(() => {
    if (isUnfiltered) return null;
    const strippedOrdinalQuery = normalizedQuery.startsWith('#')
      ? normalizedQuery.slice(1)
      : normalizedQuery;
    const indices: number[] = [];
    for (let i = 0; i < requests.length; i++) {
      const r = requests[i];
      if (modelFilter !== 'all' && (r.model || '') !== modelFilter) {
        continue;
      }
      if (normalizedQuery !== '') {
        const ordinalText = String(i + 1);
        const matchesOrdinal = strippedOrdinalQuery !== '' && ordinalText.includes(strippedOrdinalQuery);
        const matchesLabel = r.label.toLowerCase().includes(normalizedQuery);
        const matchesModel = r.model !== null && r.model.toLowerCase().includes(normalizedQuery);
        const matchesRequestId = r.requestId.toLowerCase().includes(normalizedQuery);
        const matchesTime = r.occurredAtUtc !== null && r.occurredAtUtc.toLowerCase().includes(normalizedQuery);
        if (!matchesOrdinal && !matchesLabel && !matchesModel && !matchesRequestId && !matchesTime) {
          continue;
        }
      }
      indices.push(i);
    }
    return indices;
  }, [isUnfiltered, modelFilter, normalizedQuery, requests]);

  const matchedCount = filteredIndices === null ? total : filteredIndices.length;
  const totalPages = Math.max(1, Math.ceil(matchedCount / REQUEST_PAGE_SIZE));
  const safePage = Math.min(Math.max(1, listPage), totalPages);
  const pageStart = (safePage - 1) * REQUEST_PAGE_SIZE;
  const pageEnd = Math.min(matchedCount, pageStart + REQUEST_PAGE_SIZE);

  useEffect(() => {
    if (listPage > totalPages) {
      setListPage(totalPages);
      setPageJumpInput(String(totalPages));
    }
  }, [listPage, totalPages]);

  const pageRows = useMemo(() => {
    const rows: Array<{ originalIndex: number; item: ComparableRequestItem }> = [];
    if (filteredIndices === null) {
      for (let i = pageStart; i < pageEnd; i++) {
        rows.push({ originalIndex: i, item: requests[i] });
      }
    } else {
      for (let i = pageStart; i < pageEnd; i++) {
        const origIdx = filteredIndices[i];
        rows.push({ originalIndex: origIdx, item: requests[origIdx] });
      }
    }
    return rows;
  }, [filteredIndices, pageEnd, pageStart, requests]);

  if (total < 2) {
    return null;
  }

  const goToListPage = (target: number) => {
    const clamped = Math.min(Math.max(1, Math.trunc(target)), totalPages);
    setListPage(clamped);
    setPageJumpInput(String(clamped));
  };

  const applyOrdinal = (target: 'from' | 'to', rawValue: string) => {
    const parsed = Number.parseInt(rawValue.trim(), 10);
    if (!Number.isFinite(parsed)) {
      setPickerHint(`请输入 1–${formatNumber(total)} 之间的请求序号`);
      return;
    }
    const clamped = Math.min(Math.max(1, parsed), total);
    const picked = requests[clamped - 1];
    if (target === 'from') {
      setFromIndexInput(String(clamped));
      onChangeFrom(picked.eventId);
    } else {
      setToIndexInput(String(clamped));
      onChangeTo(picked.eventId);
    }
    setPickerHint(
      clamped !== parsed
        ? `序号已自动约束至有效范围 #${formatNumber(clamped)}（共 ${formatNumber(total)} 条）`
        : null
    );
  };

  const locateInList = (target: 'from' | 'to') => {
    const idx = target === 'from' ? fromIndex : toIndex;
    const label = target === 'from' ? '起点 A' : '终点 B';
    if (idx < 0) return;

    if (filteredIndices === null) {
      const targetPage = Math.floor(idx / REQUEST_PAGE_SIZE) + 1;
      setListExpanded(true);
      goToListPage(targetPage);
      setPickerHint(`已定位到${label}（#${formatNumber(idx + 1)}，第 ${formatNumber(targetPage)} 页）`);
      return;
    }

    const posInFiltered = filteredIndices.indexOf(idx);
    if (posInFiltered < 0) {
      setPickerHint(`当前筛选结果不包含${label}（#${formatNumber(idx + 1)}），请点击「清除筛选」后定位`);
      return;
    }
    const targetPage = Math.floor(posInFiltered / REQUEST_PAGE_SIZE) + 1;
    setListExpanded(true);
    goToListPage(targetPage);
    setPickerHint(`已在筛选结果中定位到${label}（#${formatNumber(idx + 1)}，第 ${formatNumber(targetPage)} 页）`);
  };

  const handleListPageJump = () => {
    const parsed = Number.parseInt(pageJumpInput.trim(), 10);
    if (!Number.isFinite(parsed)) {
      setPickerHint(`请输入 1–${formatNumber(totalPages)} 之间的页码`);
      return;
    }
    goToListPage(parsed);
    setPickerHint(null);
  };

  const renderEndpointCard = (
    role: 'from' | 'to',
    title: string,
    index: number,
    item: ComparableRequestItem | null,
    inputValue: string,
    setInputValue: (val: string) => void,
    onSelectIndex: (idx: number) => void
  ) => (
    <div
      style={{
        border: '1px solid var(--border)',
        borderRadius: 10,
        padding: '10px 12px',
        background: 'var(--surface-subtle)',
        display: 'flex',
        flexDirection: 'column',
        gap: 8
      }}
    >
      <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
        <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
          <span style={{ fontWeight: 700, fontSize: 12.5 }}>{title}</span>
          <span className="badge badge-info num">
            {index >= 0 ? `#${formatNumber(index + 1)} / ${formatNumber(total)}` : '未选择'}
          </span>
        </div>

        <div style={{ display: 'flex', gap: 4, flexWrap: 'wrap' }}>
          <button
            className="btn btn-sm"
            disabled={index === 0}
            onClick={() => {
              setPickerHint(null);
              onSelectIndex(0);
            }}
          >
            首条
          </button>
          <button
            className="btn btn-sm"
            disabled={index <= 0}
            onClick={() => {
              setPickerHint(null);
              onSelectIndex(Math.max(0, index - 1));
            }}
          >
            上一条
          </button>
          <button
            className="btn btn-sm"
            disabled={index < 0 || index >= total - 1}
            onClick={() => {
              setPickerHint(null);
              onSelectIndex(Math.min(total - 1, index + 1));
            }}
          >
            下一条
          </button>
          <button
            className="btn btn-sm"
            disabled={index === total - 1}
            onClick={() => {
              setPickerHint(null);
              onSelectIndex(total - 1);
            }}
          >
            末条
          </button>
        </div>
      </div>

      <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
        <span style={{ fontSize: 12, color: 'var(--text-secondary)' }}>序号输入</span>
        <input
          type="number"
          min={1}
          max={total}
          className="input num"
          style={{ width: 98, height: 28, fontSize: 12 }}
          placeholder={`1–${total}`}
          value={inputValue}
          onChange={(e) => setInputValue(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'Enter') applyOrdinal(role, inputValue);
          }}
          aria-label={`${title}序号`}
        />
        <button className="btn btn-sm" onClick={() => applyOrdinal(role, inputValue)}>
          定位
        </button>
        <button className="btn btn-sm" onClick={() => locateInList(role)}>
          在列表中查看
        </button>
      </div>

      {item && (
        <div
          style={{
            background: 'var(--surface)',
            border: '1px solid var(--border)',
            borderRadius: 6,
            padding: '6px 9px',
            fontSize: 12
          }}
        >
          <div style={{ fontWeight: 600, wordBreak: 'break-word' }}>{item.label}</div>
          <div style={{ fontSize: 11.5, color: 'var(--text-muted)', marginTop: 2 }} className="num">
            模型：{item.model || '未知'} · 输入 {formatNumber(item.inputValue)} · 输出 {formatNumber(item.outputValue)}
            {item.occurredAtUtc ? ` · ${formatLocalTime(item.occurredAtUtc)}` : ''}
          </div>
        </div>
      )}
    </div>
  );

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 12, marginTop: 12 }}>
      {/* Quick selection presets */}
      <div
        style={{
          display: 'flex',
          alignItems: 'center',
          justifyContent: 'space-between',
          flexWrap: 'wrap',
          gap: 8,
          padding: '8px 10px',
          background: 'var(--surface-subtle)',
          border: '1px solid var(--border)',
          borderRadius: 8
        }}
      >
        <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap', fontSize: 12 }}>
          <span className="num" style={{ color: 'var(--text-secondary)' }}>
            共 <strong>{formatNumber(total)}</strong> 条可比较请求（分页展示，避免渲染海量下拉项）
          </span>
          {fromEventId && fromEventId === toEventId && (
            <span className="badge badge-warn">起点与终点相同</span>
          )}
        </div>

        <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
          <button
            className="btn btn-sm"
            onClick={() => {
              setPickerHint(null);
              onChangePair(requests[0].eventId, requests[total - 1].eventId);
            }}
            title={`选择第 1 条与第 ${formatNumber(total)} 条`}
          >
            首 → 尾 (#1 → #{formatNumber(total)})
          </button>
          <button
            className="btn btn-sm"
            onClick={() => {
              setPickerHint(null);
              onChangePair(requests[0].eventId, requests[1].eventId);
            }}
          >
            首 → 次 (#1 → #2)
          </button>
          <button
            className="btn btn-sm"
            onClick={() => {
              setPickerHint(null);
              onChangePair(requests[total - 2].eventId, requests[total - 1].eventId);
            }}
          >
            倒数第 2 → 末次
          </button>
          <button
            className="btn btn-sm"
            disabled={!fromEventId || !toEventId || fromEventId === toEventId}
            onClick={() => {
              setPickerHint(null);
              onChangePair(toEventId, fromEventId);
            }}
          >
            交换 A / B
          </button>
        </div>
      </div>

      {/* Point A & Point B controls */}
      <div className="grid-2" style={{ gap: 12 }}>
        {renderEndpointCard(
          'from',
          '起点响应 A',
          fromIndex,
          fromItem,
          fromIndexInput,
          setFromIndexInput,
          (idx) => onChangeFrom(requests[idx].eventId)
        )}
        {renderEndpointCard(
          'to',
          '终点响应 B',
          toIndex,
          toItem,
          toIndexInput,
          setToIndexInput,
          (idx) => onChangeTo(requests[idx].eventId)
        )}
      </div>

      {pickerHint && (
        <div
          style={{
            fontSize: 12,
            color: 'var(--accent)',
            display: 'flex',
            justifyContent: 'space-between',
            alignItems: 'center',
            padding: '6px 10px',
            background: 'var(--accent-soft)',
            border: '1px solid #bfdbfe',
            borderRadius: 6
          }}
        >
          <span>{pickerHint}</span>
          <button
            className="btn btn-sm"
            style={{ padding: '1px 7px', fontSize: 11 }}
            onClick={() => setPickerHint(null)}
          >
            关闭
          </button>
        </div>
      )}

      {/* Searchable & Paginated bounded request list */}
      <div
        style={{
          border: '1px solid var(--border)',
          borderRadius: 10,
          overflow: 'hidden',
          background: 'var(--surface)'
        }}
      >
        <div
          style={{
            padding: '8px 12px',
            background: 'var(--surface-subtle)',
            borderBottom: listExpanded ? '1px solid var(--border)' : 'none',
            display: 'flex',
            alignItems: 'center',
            justifyContent: 'space-between',
            flexWrap: 'wrap',
            gap: 8
          }}
        >
          <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap', flex: 1, minWidth: 220 }}>
            <span style={{ fontWeight: 600, fontSize: 12.5 }}>筛选与分页选择</span>
            {listExpanded && (
              <>
                <input
                  type="text"
                  className="input"
                  style={{ width: 250, height: 28, fontSize: 12 }}
                  placeholder="按序号 / 标签 / 模型 / 请求 ID 筛选..."
                  value={searchText}
                  onChange={(e) => setSearchText(e.target.value)}
                  aria-label="筛选可比较请求"
                />
                {availableModels.length > 0 && (
                  <select
                    className="select"
                    style={{ height: 28, fontSize: 12 }}
                    value={modelFilter}
                    onChange={(e) => setModelFilter(e.target.value)}
                    aria-label="按模型筛选"
                  >
                    <option value="all">全部模型 ({availableModels.length})</option>
                    {availableModels.map((m) => (
                      <option key={m} value={m}>
                        {m}
                      </option>
                    ))}
                  </select>
                )}
                {(searchText !== '' || modelFilter !== 'all') && (
                  <button
                    className="btn btn-sm"
                    onClick={() => {
                      setSearchText('');
                      setModelFilter('all');
                      setPickerHint(null);
                    }}
                  >
                    清除筛选
                  </button>
                )}
              </>
            )}
          </div>

          <button className="btn btn-sm" onClick={() => setListExpanded((v) => !v)}>
            {listExpanded ? '收起请求列表' : '展开请求列表'}
          </button>
        </div>

        {listExpanded && (
          <>
            <div style={{ maxHeight: 240, overflowY: 'auto' }}>
              {pageRows.length === 0 ? (
                <div className="empty-state" style={{ padding: '20px 12px' }}>
                  未找到匹配的可比较请求，请调整关键词或模型筛选条件
                </div>
              ) : (
                <table className="data-table">
                  <thead>
                    <tr>
                      <th style={{ width: 76 }}>序号</th>
                      <th>请求标签 / 时间</th>
                      <th>模型</th>
                      <th className="right">输入</th>
                      <th className="right">输出</th>
                      <th className="right" style={{ width: 156 }}>
                        设为对比点
                      </th>
                    </tr>
                  </thead>
                  <tbody>
                    {pageRows.map(({ originalIndex, item }) => {
                      const isA = item.eventId === fromEventId;
                      const isB = item.eventId === toEventId;
                      return (
                        <tr key={item.eventId} className={isA || isB ? 'selected' : undefined}>
                          <td className="mono num" style={{ color: 'var(--text-muted)' }}>
                            #{formatNumber(originalIndex + 1)}
                          </td>
                          <td style={{ fontSize: 12 }}>
                            <div style={{ fontWeight: 600 }}>{item.label}</div>
                            {item.occurredAtUtc && (
                              <div style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                                {formatLocalTime(item.occurredAtUtc)}
                              </div>
                            )}
                          </td>
                          <td style={{ fontSize: 12 }}>{item.model || '未知'}</td>
                          <td className="right num">{formatNumber(item.inputValue)}</td>
                          <td className="right num">{formatNumber(item.outputValue)}</td>
                          <td className="right">
                            <div style={{ display: 'inline-flex', gap: 4 }}>
                              <button
                                className={`btn btn-sm ${isA ? 'btn-primary' : ''}`}
                                onClick={() => {
                                  setPickerHint(null);
                                  onChangeFrom(item.eventId);
                                }}
                              >
                                {isA ? '当前 A' : '设为 A'}
                              </button>
                              <button
                                className={`btn btn-sm ${isB ? 'btn-primary' : ''}`}
                                onClick={() => {
                                  setPickerHint(null);
                                  onChangeTo(item.eventId);
                                }}
                              >
                                {isB ? '当前 B' : '设为 B'}
                              </button>
                            </div>
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              )}
            </div>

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
                fontSize: 12
              }}
            >
              <span className="num" style={{ color: 'var(--text-muted)' }}>
                匹配 {formatNumber(matchedCount)} / {formatNumber(total)} 条 · 本页{' '}
                {matchedCount > 0 ? `${formatNumber(pageStart + 1)}–${formatNumber(pageEnd)}` : '0'} · 第{' '}
                {formatNumber(safePage)} / {formatNumber(totalPages)} 页（每页 {REQUEST_PAGE_SIZE} 条）
              </span>

              <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                <button className="btn btn-sm" disabled={safePage <= 1} onClick={() => goToListPage(1)}>
                  首页
                </button>
                <button className="btn btn-sm" disabled={safePage <= 1} onClick={() => goToListPage(safePage - 1)}>
                  上一页
                </button>
                <input
                  type="number"
                  min={1}
                  max={totalPages}
                  className="input num"
                  style={{ width: 64, height: 26, padding: '0 6px', fontSize: 12 }}
                  value={pageJumpInput}
                  onChange={(e) => setPageJumpInput(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter') handleListPageJump();
                  }}
                  aria-label="可比较请求页码"
                />
                <button className="btn btn-sm" onClick={handleListPageJump}>
                  跳转
                </button>
                <button
                  className="btn btn-sm"
                  disabled={safePage >= totalPages}
                  onClick={() => goToListPage(safePage + 1)}
                >
                  下一页
                </button>
                <button
                  className="btn btn-sm"
                  disabled={safePage >= totalPages}
                  onClick={() => goToListPage(totalPages)}
                >
                  末页
                </button>
              </div>
            </div>
          </>
        )}
      </div>
    </div>
  );
};
