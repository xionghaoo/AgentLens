import React from 'react';
import { formatSanitizedLocation, sanitizeUiError, type SanitizedUiError } from '../errorSanitize';

interface ErrorBoundaryProps {
  children: React.ReactNode;
}

interface ErrorBoundaryState {
  info: SanitizedUiError | null;
}

export class ErrorBoundary extends React.Component<ErrorBoundaryProps, ErrorBoundaryState> {
  public constructor(props: ErrorBoundaryProps) {
    super(props);
    this.state = { info: null };
  }

  public static getDerivedStateFromError(error: unknown): ErrorBoundaryState {
    return {
      info: sanitizeUiError(error, undefined, '界面渲染失败')
    };
  }

  public componentDidCatch(error: unknown, errorInfo: React.ErrorInfo): void {
    this.setState({
      info: sanitizeUiError(error, errorInfo.componentStack ?? undefined, '界面渲染失败')
    });
  }

  public render(): React.ReactNode {
    const info = this.state.info;
    if (!info) {
      return this.props.children;
    }
    const location = formatSanitizedLocation(info);
    return (
      <div style={{ maxWidth: 640, margin: '80px auto', padding: 28 }} className="card" role="alert">
        <h2 style={{ margin: '0 0 12px' }}>AgentLens 界面渲染失败</h2>
        <div>错误种类：{info.kind}</div>
        <div>原因：{info.reason}</div>
        {location ? <div>位置：{location}</div> : null}
      </div>
    );
  }
}
