import type { AgentLensBridge } from '../../shared/bridge';

declare global {
  interface Window {
    agentLens?: AgentLensBridge;
  }
}

export function isDesktopBridgeAvailable(): boolean {
  return typeof window !== 'undefined' && typeof window.agentLens === 'object' && window.agentLens !== null;
}

export function getBridge(): AgentLensBridge {
  if (!window.agentLens) {
    throw new Error('未检测到 AgentLens 桌面安全 IPC 桥接。请通过 Tauri 桌面端启动应用。');
  }
  return window.agentLens;
}
