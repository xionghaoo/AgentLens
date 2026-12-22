export interface SanitizedUiError {
  kind: string;
  reason: string;
  component: string;
  file: string;
  line: string;
  column: string;
}

const SAFE_TOKEN = /^[A-Za-z][A-Za-z0-9]+$/;
const SAFE_FILE = /^[A-Za-z0-9._-]+\.(?:js|mjs|cjs|ts|tsx|jsx)$/;
const SAFE_COMPONENT = /^[A-Za-z][A-Za-z0-9_]*$/;

function readSafeKind(error: unknown): string {
  if (error instanceof Error && SAFE_TOKEN.test(error.name)) {
    return error.name;
  }
  return 'Error';
}

function staticReason(kind: string, fallback: string): string {
  if (kind === 'TypeError') {
    return '类型错误，界面无法完成渲染';
  }
  if (kind === 'ReferenceError') {
    return '引用了当前环境不可用的接口';
  }
  if (kind === 'SyntaxError') {
    return '脚本语法错误，界面无法继续渲染';
  }
  if (kind === 'RangeError') {
    return '数值或调用栈超出可用范围';
  }
  if (kind === 'ChunkLoadError') {
    return '界面脚本加载失败';
  }
  return fallback;
}

function firstSafeFileFrame(stack: string | undefined): { file: string; line: string; column: string } {
  if (!stack) {
    return { file: '', line: '', column: '' };
  }
  const match = stack.match(/([A-Za-z0-9._-]+\.(?:js|mjs|cjs|ts|tsx|jsx)):(\d+):(\d+)/);
  if (!match || !SAFE_FILE.test(match[1])) {
    return { file: '', line: '', column: '' };
  }
  return { file: match[1], line: match[2], column: match[3] };
}

function firstSafeComponent(componentStack: string | undefined): string {
  if (!componentStack) {
    return '';
  }
  const lines = componentStack.split('\n');
  for (const line of lines) {
    const match = line.match(/^\s*at\s+([A-Za-z][A-Za-z0-9_]*)/);
    if (!match) {
      continue;
    }
    const name = match[1];
    if (!SAFE_COMPONENT.test(name)) {
      continue;
    }
    if (name === 'ErrorBoundary' || name === 'AppErrorBoundary') {
      continue;
    }
    return name;
  }
  return '';
}

export function sanitizeUiError(
  error: unknown,
  componentStack: string | undefined,
  fallbackReason: string
): SanitizedUiError {
  const kind = readSafeKind(error);
  const stack = error instanceof Error ? error.stack : undefined;
  const frame = firstSafeFileFrame(stack);
  return {
    kind,
    reason: staticReason(kind, fallbackReason),
    component: firstSafeComponent(componentStack),
    file: frame.file,
    line: frame.line,
    column: frame.column
  };
}

export function formatSanitizedLocation(info: SanitizedUiError): string {
  const parts: string[] = [];
  if (info.component) {
    parts.push(info.component);
  }
  if (info.file) {
    const position = info.line ? `${info.file}:${info.line}${info.column ? `:${info.column}` : ''}` : info.file;
    parts.push(position);
  } else if (info.line) {
    parts.push(`第 ${info.line} 行${info.column ? ` 第 ${info.column} 列` : ''}`);
  }
  return parts.join(' · ');
}
