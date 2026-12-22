import React from 'react';

export const BrandLogoIcon: React.FC<{ size?: number }> = ({ size = 30 }) => (
  <svg width={size} height={size} viewBox="0 0 36 36" fill="none" aria-hidden="true">
    <rect width="36" height="36" rx="9" fill="#1D4ED8" />
    <rect x="1" y="1" width="34" height="34" rx="8" stroke="rgba(255,255,255,0.22)" />
    <circle cx="16.5" cy="16.5" r="7.5" stroke="#FFFFFF" strokeWidth="2.4" />
    <circle cx="16.5" cy="16.5" r="3" fill="#60A5FA" />
    <path d="M22.2 22.2L27.5 27.5" stroke="#FFFFFF" strokeWidth="2.6" strokeLinecap="round" />
    <path d="M10.5 11.5L13 14" stroke="#93C5FD" strokeWidth="1.6" strokeLinecap="round" />
  </svg>
);

export const OverviewIcon: React.FC = () => (
  <svg width="17" height="17" viewBox="0 0 20 20" fill="none" aria-hidden="true">
    <rect x="2.5" y="2.5" width="6.2" height="6.2" rx="1.6" stroke="currentColor" strokeWidth="1.6" />
    <rect x="11.3" y="2.5" width="6.2" height="6.2" rx="1.6" stroke="currentColor" strokeWidth="1.6" />
    <rect x="2.5" y="11.3" width="6.2" height="6.2" rx="1.6" stroke="currentColor" strokeWidth="1.6" />
    <rect x="11.3" y="11.3" width="6.2" height="6.2" rx="1.6" stroke="currentColor" strokeWidth="1.6" />
  </svg>
);

export const SessionsIcon: React.FC = () => (
  <svg width="17" height="17" viewBox="0 0 20 20" fill="none" aria-hidden="true">
    <path d="M4 5.5H16M4 10H13.5M4 14.5H11" stroke="currentColor" strokeWidth="1.65" strokeLinecap="round" />
    <circle cx="15.8" cy="14.5" r="2.1" stroke="currentColor" strokeWidth="1.5" />
  </svg>
);

export const UsageIcon: React.FC = () => (
  <svg width="17" height="17" viewBox="0 0 20 20" fill="none" aria-hidden="true">
    <path d="M3.5 16.5H16.5" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" />
    <rect x="4.5" y="10" width="2.8" height="6.5" rx="0.8" fill="currentColor" opacity="0.7" />
    <rect x="8.8" y="6.5" width="2.8" height="10" rx="0.8" fill="currentColor" />
    <rect x="13.1" y="3.8" width="2.8" height="12.7" rx="0.8" fill="currentColor" opacity="0.85" />
  </svg>
);

export const ContextIcon: React.FC = () => (
  <svg width="17" height="17" viewBox="0 0 20 20" fill="none" aria-hidden="true">
    <path d="M10 3L17 6.8L10 10.6L3 6.8L10 3Z" stroke="currentColor" strokeWidth="1.5" strokeLinejoin="round" />
    <path d="M3 10.4L10 14.2L17 10.4" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" />
    <path d="M3 13.8L10 17.5L17 13.8" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" opacity="0.7" />
  </svg>
);

export const ToolsIcon: React.FC = () => (
  <svg width="17" height="17" viewBox="0 0 20 20" fill="none" aria-hidden="true">
    <path
      d="M12.6 4.4A3.8 3.8 0 0 0 7.7 9.3L3.7 13.3A1.7 1.7 0 1 0 6.1 15.7L10.1 11.7A3.8 3.8 0 0 0 15 6.8L12.8 9L10.4 6.6L12.6 4.4Z"
      stroke="currentColor"
      strokeWidth="1.5"
      strokeLinejoin="round"
    />
  </svg>
);

export const SourcesIcon: React.FC = () => (
  <svg width="17" height="17" viewBox="0 0 20 20" fill="none" aria-hidden="true">
    <ellipse cx="10" cy="5.2" rx="6.2" ry="2.4" stroke="currentColor" strokeWidth="1.55" />
    <path d="M3.8 5.2V10C3.8 11.3 6.6 12.4 10 12.4C13.4 12.4 16.2 11.3 16.2 10V5.2" stroke="currentColor" strokeWidth="1.55" />
    <path d="M3.8 10V14.8C3.8 16.1 6.6 17.2 10 17.2C13.4 17.2 16.2 16.1 16.2 14.8V10" stroke="currentColor" strokeWidth="1.55" />
  </svg>
);

export const ShieldIcon: React.FC = () => (
  <svg width="15" height="15" viewBox="0 0 20 20" fill="none" aria-hidden="true">
    <path
      d="M10 2.5L16 5V9.8C16 13.6 13.4 16.8 10 17.8C6.6 16.8 4 13.6 4 9.8V5L10 2.5Z"
      stroke="currentColor"
      strokeWidth="1.6"
      strokeLinejoin="round"
    />
    <path d="M7.5 10.1L9.2 11.8L12.8 8.2" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" />
  </svg>
);
