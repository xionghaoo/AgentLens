import type { ContextCategory, IssueCode, OptimizationRuleId, RuleSetting } from './types';

export const APP_VERSION = '1.0.0';
export const SCHEMA_VERSION = 2;
export const RULE_VERSION = 'v1.0.0';
export const TOKENIZER_FALLBACK_ID = 'utf8_char_approx_v1';

export const MAX_LINE_BYTES = 16 * 1024 * 1024; // 16 MiB single-line budget
export const READ_CHUNK_BYTES = 64 * 1024; // 64 KiB streaming chunk
export const WATCH_DEBOUNCE_MS = 250;
export const SCAN_PROGRESS_THROTTLE_MS = 250;
export const PERIODIC_RESCAN_MS = 60_000;
export const MAX_QUEUE_FILES = 2_048;
export const MAX_BATCH_RECORDS = 500;
export const MAX_BATCH_MS = 200;
export const MAX_BACKOFF_MS = 60_000;
export const INITIAL_BACKOFF_MS = 1_000;

export const DEFAULT_PREVIEW_BYTES = 4 * 1024; // 4 KiB
export const MAX_PREVIEW_BYTES = 64 * 1024; // 64 KiB
export const MAX_PAGE_LIMIT = 200;
export const DEFAULT_PAGE_LIMIT = 50;
export const PRIORITY_RECENT_FILES = 20;
export const DEFAULT_SCAN_DAYS = 30;
export const DEFAULT_INDEX_RETENTION_DAYS = 90;
export const DEFAULT_DIAGNOSTICS_RETENTION_DAYS = 14;
export const ANCHOR_WINDOW_BYTES = 512;

export const MAX_SAFE_NONNEG_INT = Number.MAX_SAFE_INTEGER;

export const CONTEXT_CATEGORY_LABELS: Record<ContextCategory, string> = {
  base_instructions: '基础指令',
  app_environment: '应用环境',
  permissions: '权限说明',
  tool_definitions: '工具定义',
  deferred_tool_catalog: '延迟工具目录',
  skill_catalog: '技能目录',
  skill_body: '技能正文',
  user_input: '用户输入',
  history_reply: '历史回复',
  tool_output: '工具返回'
};

export const ISSUE_CODE_LABELS: Record<IssueCode, { label: string; hint: string }> = {
  PARSE_ERROR: {
    label: 'JSON 解析失败',
    hint: '单行损坏已跳过并保留字节偏移，不影响后续行解析；可检查客户端写入是否中断。'
  },
  SCHEMA_CHANGED: {
    label: '字段结构漂移',
    hint: '关键字段类型与当前适配器版本不一致，对应指标已停止计算并降级为未知。'
  },
  PARTIAL_LINE: {
    label: '末尾半行待补齐',
    hint: '活动文件末尾尚未写入换行符，游标未前进，补齐后将自动解析。'
  },
  LINE_TOO_LONG: {
    label: '单行超 16 MiB 限制',
    hint: '超大记录已流式跳过，建议在工具调用侧限制单次输出体积。'
  },
  DUPLICATE_RECORD: {
    label: '重复记录已去重',
    hint: '检测到同源同响应/偏移的重复记录，统计口径仅保留主事实。'
  },
  UNLINKED_TOOL_CALL: {
    label: '工具调用无法配对',
    hint: '存在缺少调用 ID 的并发调用或孤立工具返回，已保留在未关联列表且不估算单次耗时。'
  },
  PERMISSION_DENIED: {
    label: '权限不足或文件占用',
    hint: '已触发指数退避重试（最长 60 秒），请确认文件未被独占锁定或当前用户有只读权限。'
  },
  MISSING_TIMESTAMP: {
    label: '缺少事件时间戳',
    hint: '已按文件字节偏移保持顺序，可在「未定日期」筛选下查看，不虚构日期与耗时。'
  },
  USAGE_CONFLICT: {
    label: '用量口径冲突',
    hint: '检测到缓存大于输入或明细与快照不一致，保留源端原始字段并禁止非法相减。'
  },
  INTEGER_OVERFLOW: {
    label: '整数字段超限',
    hint: '非负 64 位整数字段异常，该项已置为未知并记录诊断。'
  },
  FILE_REPLACED: {
    label: '源文件已替换',
    hint: '文件物理标识或内容锚点已变化，已建立新代次并拒绝基于旧定位回读原文。'
  },
  FILE_TRUNCATED: {
    label: '源文件被截断',
    hint: '文件长度小于已提交偏移，已自动建立新代次并隔离重叠区间。'
  },
  QUEUE_OVERFLOW: {
    label: '文件监听队列溢出',
    hint: '单批变更超过 2,048 个文件上限，已标记目录待全量校对。'
  },
  SYMLINK_BLOCKED: {
    label: '越界符号链接已拦截',
    hint: '检测到指向授权根目录之外的符号链接或重解析点，已按安全边界拒绝读取。'
  },
  SOURCE_DENIED: {
    label: '未授权目录访问被拒绝',
    hint: '仅允许通过本机目录选择器或明确授权探测结果登记的数据源路径。'
  },
  DISK_FULL: {
    label: '磁盘空间不足',
    hint: 'SQLite 写入受阻，请释放本机应用数据目录空间后重试。'
  }
};

export const DEFAULT_RULE_SETTINGS: RuleSetting[] = [
  {
    ruleId: 'repeated_read',
    enabled: true,
    label: '重复读取检测',
    description: '同轮、同文件标识、相同范围和内容指纹重复读取达到阈值时提示',
    thresholdJson: { minCount: 3 }
  },
  {
    ruleId: 'large_output',
    enabled: true,
    label: '大体积工具输出',
    description: '单次工具结果达到估算 Token 或字节数阈值时提示分页或字段裁剪',
    thresholdJson: { minTokens: 8000, minBytes: 32768 }
  },
  {
    ruleId: 'tool_retry',
    enabled: true,
    label: '高频错误重试',
    description: '相同工具与参数指纹在时间窗口内连续明确失败达到阈值时合并建议',
    thresholdJson: { minFailures: 2, windowSeconds: 60 }
  },
  {
    ruleId: 'low_usage_skill',
    enabled: true,
    label: '长期仅见目录的技能',
    description: '覆盖足够天数和会话数后，仅见目录出现但未观察到明确读取时提示',
    thresholdJson: { minDays: 30, minSessions: 10 }
  }
];

export const AGENT_DISPLAY_NAMES: Record<'codex' | 'cursor' | 'antigravity', string> = {
  codex: 'Codex',
  cursor: 'Cursor',
  antigravity: 'Antigravity'
};

export const CAPABILITY_LABELS: Record<
  'available' | 'partial' | 'needs_config' | 'unavailable',
  string
> = {
  available: '可用',
  partial: '部分可用',
  needs_config: '需配置',
  unavailable: '不可用'
};

export const QUALITY_LABELS: Record<'reported' | 'derived' | 'estimated' | 'unknown', string> = {
  reported: '源端报告',
  derived: '规则推导',
  estimated: '本地估算',
  unknown: '未知'
};

export const LINK_LEVEL_LABELS: Record<'exact' | 'inferred' | 'unlinked', string> = {
  exact: '精确关联',
  inferred: '推断关联',
  unlinked: '未关联'
};
