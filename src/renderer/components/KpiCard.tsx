import React from 'react';
import type { MetricQuality } from '../../shared/types';
import { QualityBadge } from './Badge';

interface KpiCardProps {
  label: string;
  valueText: React.ReactNode;
  isUnknown?: boolean;
  quality?: MetricQuality;
  subtext: React.ReactNode;
  onClick?: () => void;
}

export const KpiCard: React.FC<KpiCardProps> = ({
  label,
  valueText,
  isUnknown = false,
  quality,
  subtext,
  onClick
}) => {
  return (
    <div
      className={`kpi-card ${onClick ? 'clickable' : ''}`}
      onClick={onClick}
      role={onClick ? 'button' : undefined}
      tabIndex={onClick ? 0 : undefined}
      onKeyDown={(e) => {
        if (onClick && (e.key === 'Enter' || e.key === ' ')) {
          e.preventDefault();
          onClick();
        }
      }}
    >
      <div className="kpi-top">
        <span className="kpi-label">{label}</span>
        {quality && <QualityBadge quality={quality} />}
      </div>
      <div className={`kpi-value num ${isUnknown ? 'unknown' : ''}`}>{valueText}</div>
      <div className="kpi-foot">{subtext}</div>
    </div>
  );
};
