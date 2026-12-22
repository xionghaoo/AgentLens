import React, { useEffect, useRef, useState } from 'react';
import * as echarts from 'echarts';

interface EChartBoxProps {
  option: echarts.EChartsOption;
  height?: number;
  onPointClick?: (params: { name?: string; seriesName?: string; dataIndex?: number }) => void;
}

export const EChartBox: React.FC<EChartBoxProps> = ({ option, height = 270, onPointClick }) => {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const instanceRef = useRef<echarts.ECharts | null>(null);
  const [chartError, setChartError] = useState<string | null>(null);

  useEffect(() => {
    const el = containerRef.current;
    if (!el) return;
    let chart: echarts.ECharts | null = null;
    let ro: ResizeObserver | null = null;
    try {
      chart = echarts.init(el, undefined, { renderer: 'canvas' });
      instanceRef.current = chart;
      if (typeof ResizeObserver !== 'undefined') {
        ro = new ResizeObserver(() => {
          chart?.resize();
        });
        ro.observe(el);
      }
    } catch (err) {
      const kind = err instanceof Error && /^[A-Za-z][A-Za-z0-9]+$/.test(err.name) ? err.name : 'Error';
      setChartError(`图表初始化失败（${kind}）`);
    }
    return () => {
      if (ro) {
        ro.disconnect();
      }
      if (chart) {
        chart.dispose();
      }
      instanceRef.current = null;
    };
  }, []);

  useEffect(() => {
    const chart = instanceRef.current;
    if (!chart) return;
    try {
      chart.setOption(option, { notMerge: true });
      setChartError(null);
    } catch (err) {
      const kind = err instanceof Error && /^[A-Za-z][A-Za-z0-9]+$/.test(err.name) ? err.name : 'Error';
      setChartError(`图表渲染失败（${kind}）`);
    }
  }, [option]);

  useEffect(() => {
    const chart = instanceRef.current;
    if (!chart || !onPointClick) return;
    const handler = (params: { name?: string; seriesName?: string; dataIndex?: number }) => {
      onPointClick(params);
    };
    chart.on('click', handler);
    return () => {
      chart.off('click', handler);
    };
  }, [onPointClick]);

  return (
    <div>
      {chartError ? <div className="empty-state">{chartError}</div> : null}
      <div ref={containerRef} style={{ width: '100%', height, display: chartError ? 'none' : 'block' }} />
    </div>
  );
};
