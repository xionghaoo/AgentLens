interface TauriEventEnvelope<T> {
  payload: T;
}

interface TauriGlobalApi {
  core: {
    invoke: <T>(command: string, args?: Record<string, unknown>) => Promise<T>;
  };
  event: {
    listen: <T>(
      event: string,
      handler: (event: TauriEventEnvelope<T>) => void
    ) => Promise<() => void>;
  };
}

declare global {
  interface Window {
    __TAURI__?: TauriGlobalApi;
    __TAURI_INTERNALS__?: {
      invoke: <T>(command: string, args?: Record<string, unknown>) => Promise<T>;
    };
  }
}

const P1_MODULES = ['hooks', 'billing', 'experiments', 'tray'] as const;

function isP1Module(module: string): boolean {
  return (P1_MODULES as readonly string[]).includes(module);
}

async function invokeP1Command<T>(payload: Record<string, unknown>): Promise<T> {
  const args = { payload };
  if (window.__TAURI__?.core?.invoke) {
    return window.__TAURI__.core.invoke<T>('p1', args);
  }
  if (window.__TAURI_INTERNALS__?.invoke) {
    return window.__TAURI_INTERNALS__.invoke<T>('p1', args);
  }
  throw new Error('未检测到 AgentLens Tauri IPC 桥接');
}

export async function p1<T>(
  module: string,
  action: string,
  payload?: Record<string, unknown>
): Promise<T> {
  if (!isP1Module(module)) {
    throw new Error(`UNKNOWN_P1_MODULE:${module}`);
  }
  if (!action.trim()) {
    throw new Error('P1_ACTION_REQUIRED');
  }
  return invokeP1Command<T>({
    module,
    action,
    payload: payload ?? {}
  });
}
