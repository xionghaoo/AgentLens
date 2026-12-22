(function () {
  var BOOT_TIMEOUT_MS = 8000;
  var mounted = false;
  var failed = false;

  function safeToken(value) {
    if (typeof value !== 'string' || value.length === 0) {
      return '';
    }
    var cleaned = value.split('?')[0].split('#')[0];
    var parts = cleaned.split(/[/\\]/);
    var base = parts[parts.length - 1] || '';
    if (!/^[A-Za-z0-9._-]+$/.test(base)) {
      return '';
    }
    return base;
  }

  function safeKind(value) {
    if (typeof value !== 'string' || value.length === 0) {
      return 'Error';
    }
    if (!/^[A-Za-z][A-Za-z0-9]+$/.test(value)) {
      return 'Error';
    }
    return value;
  }

  function parseLocation(stack) {
    if (typeof stack !== 'string' || stack.length === 0) {
      return { file: '', line: '', column: '' };
    }
    var match = stack.match(/([A-Za-z0-9._-]+\.(?:js|mjs|cjs|ts|tsx|jsx)):(\d+):(\d+)/);
    if (!match) {
      return { file: '', line: '', column: '' };
    }
    return { file: match[1], line: match[2], column: match[3] };
  }

  function reasonForKind(kind, isResource) {
    if (isResource) {
      return '主界面脚本未能加载';
    }
    if (kind === 'TypeError') {
      return '类型错误，界面启动中断';
    }
    if (kind === 'ReferenceError') {
      return '引用了当前环境不可用的接口';
    }
    if (kind === 'SyntaxError') {
      return '脚本语法错误，界面无法启动';
    }
    if (kind === 'RangeError') {
      return '数值或调用栈超出可用范围';
    }
    return '界面启动失败';
  }

  function ensurePanel() {
    var panel = document.getElementById('boot-diag-panel');
    if (panel) {
      return panel;
    }
    panel = document.createElement('div');
    panel.id = 'boot-diag-panel';
    panel.setAttribute('role', 'alert');
    panel.style.cssText = 'position:fixed;inset:0;z-index:2147483647;padding:36px 28px;background:#f5f7fb;color:#0f172a;font:14px/1.6 "Segoe UI","Microsoft YaHei UI",sans-serif;overflow:auto;';
    document.body.appendChild(panel);
    return panel;
  }

  function renderFailure(info) {
    failed = true;
    var panel = ensurePanel();
    var lines = [
      'AgentLens 界面未能启动',
      '错误种类：' + info.kind,
      '原因：' + info.reason
    ];
    if (info.file) {
      lines.push('位置：' + info.file + (info.line ? ':' + info.line : '') + (info.column ? ':' + info.column : ''));
    } else if (info.line) {
      lines.push('位置：第 ' + info.line + ' 行' + (info.column ? ' 第 ' + info.column + ' 列' : ''));
    }
    panel.textContent = '';
    var title = document.createElement('h1');
    title.style.cssText = 'margin:0 0 12px;font-size:20px;';
    title.textContent = lines[0];
    panel.appendChild(title);
    for (var i = 1; i < lines.length; i += 1) {
      var row = document.createElement('div');
      row.style.margin = '4px 0';
      row.textContent = lines[i];
      panel.appendChild(row);
    }
    var hint = document.getElementById('boot-hint');
    if (hint) {
      hint.textContent = '界面加载失败，请查看诊断信息。';
    }
  }

  function onResourceError(event) {
    var target = event.target;
    if (!target || target === window) {
      return;
    }
    var tag = target.tagName;
    if (tag !== 'SCRIPT' && tag !== 'LINK') {
      return;
    }
    var src = tag === 'SCRIPT' ? target.src : target.href;
    var file = safeToken(src);
    if (file === 'boot-diag.js') {
      return;
    }
    renderFailure({
      kind: 'ResourceError',
      reason: tag === 'SCRIPT' ? '主界面脚本未能加载' : '界面样式未能加载',
      file: file,
      line: '',
      column: ''
    });
  }

  function onRuntimeError(event) {
    if (event.target && event.target !== window && event.target.tagName) {
      return;
    }
    var err = event.error;
    var kind = safeKind(err && err.name ? err.name : 'Error');
    var loc = parseLocation(err && err.stack ? err.stack : '');
    if (!loc.file && event.filename) {
      loc.file = safeToken(event.filename);
    }
    if (!loc.line && event.lineno) {
      loc.line = String(event.lineno);
    }
    if (!loc.column && event.colno) {
      loc.column = String(event.colno);
    }
    if (mounted) {
      return;
    }
    renderFailure({
      kind: kind,
      reason: reasonForKind(kind, false),
      file: loc.file,
      line: loc.line,
      column: loc.column
    });
  }

  function onRejection(event) {
    if (mounted) {
      return;
    }
    var reason = event.reason;
    var kind = safeKind(reason && reason.name ? reason.name : 'Error');
    var loc = parseLocation(reason && reason.stack ? reason.stack : '');
    renderFailure({
      kind: kind,
      reason: '界面启动过程中出现未处理的异步失败',
      file: loc.file,
      line: loc.line,
      column: loc.column
    });
  }

  function markMounted() {
    mounted = true;
    var hint = document.getElementById('boot-hint');
    if (hint && hint.parentNode && !failed) {
      hint.parentNode.removeChild(hint);
    }
  }

  window.addEventListener('error', onResourceError, true);
  window.addEventListener('error', onRuntimeError);
  window.addEventListener('unhandledrejection', onRejection);
  window.__AGENTLENS_BOOT__ = {
    markMounted: markMounted
  };
  window.setTimeout(function () {
    if (mounted || failed) {
      return;
    }
    var root = document.getElementById('root');
    var hint = document.getElementById('boot-hint');
    if (hint || (root && root.childElementCount === 0)) {
      renderFailure({
        kind: 'BootTimeout',
        reason: '主界面脚本在限定时间内未完成挂载',
        file: '',
        line: '',
        column: ''
      });
    }
  }, BOOT_TIMEOUT_MS);
})();
