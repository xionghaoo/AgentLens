import { installTauriBridge } from './tauriBridge';
import React, { useEffect } from 'react';
import { createRoot } from 'react-dom/client';
import { App } from './App';
import { ErrorBoundary } from './components/ErrorBoundary';
import './styles.css';

declare global {
  interface Window {
    __AGENTLENS_BOOT__?: {
      markMounted: () => void;
    };
  }
}

installTauriBridge();

const BootMarker: React.FC = () => {
  useEffect(() => {
    window.__AGENTLENS_BOOT__?.markMounted();
  }, []);
  return null;
};

const container = document.getElementById('root');
if (!container) {
  throw new Error('ROOT_MISSING');
}
createRoot(container).render(
  <React.StrictMode>
    <BootMarker />
    <ErrorBoundary>
      <App />
    </ErrorBoundary>
  </React.StrictMode>
);
