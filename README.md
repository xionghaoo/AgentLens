# AgentLens — 本地 AI Agent 观测与上下文分析桌面应用

AgentLens 是一款**完全离线、零遥测、原文不落库**的本地观测与分析工具，支持 **Codex**、**Cursor** 和 **Google Antigravity** 三端本地日志目录的授权探测、增量索引、可追溯用量分析、上下文双点对比、工具/MCP/文件/技能证据以及脱敏导出与清理。

当前工程为 **Rust Tauri 2 + rusqlite**。P1 可选能力（Hook 辅助采集、Cursor 账单 CSV 导入、对照实验、系统托盘）已接入桌面端，**全部默认关闭**。使用说明见 [docs/P1使用指南.md](docs/P1使用指南.md)。

---

## v1.1.0 使用指南

打开「总览」即可查看今天、昨天、本周和本月的可核实 Token 消耗。输入已含缓存，输出不会重复叠加推理用量。没有可核实数据的日期显示为「—」。当前仅合并符合统计口径的主请求，不能把缺失用量的客户端视为零消耗。

| 要做的事 | 操作 |
| --- | --- |
| 比较近期消耗 | 切换近 7 天或近 30 天的趋势图，查看每日输入、输出和总量 |
| 定位高消耗日 | 在近一年热力图悬停查看日期及用量，点击日期筛选当天 |
| 找到消耗来源 | 在排行榜切换客户端、模型和项目，点击已标注的分组进一步筛选 |
| 核对区间 | 使用今天、昨天、本周、本月、近 7 天、近 30 天或全部。每周从周一开始，日期按本地自然日计算 |
| 查看长会话 | 在时间线按页浏览，或定位到指定证据。上下文对比仅加载可对比请求 |
| 查看存储 | 在数据源页面检查本地索引、写前日志和可回收空间。压缩会占用磁盘和写入锁，建议在没有扫描任务时手动执行 |

固定周期、趋势图和年度热力图保留各自的时间跨度，跟随客户端、项目等维度变化。「当前筛选」和排行榜同时使用日期范围。手动选择的日期保持固定，快捷日期可随本地日期滚动。

### v1.0.1 更新

- **每日用量**。在「用量分析」查看今日、筛选区间和逐日明细。输入已含缓存，输出不再额外叠加推理量。只合计字段完整、可核实的主请求，当前合计不包含 Cursor 和 Antigravity 的不可比数据。悬停或键盘聚焦可查看完整整数。
- **日期与刷新**。日期筛选与总览柱状图都按本机时区计算，从首日零点到末日的下一天零点，包含首日和末日。快速切换筛选时，只采用最新请求的结果。
- **导出**。用量页导出逐日 CSV 或 JSON，包含日期、输入、输出、总量和计入的请求数。工具页导出工具统计。总览和会话页仍按会话导出，跨天会话的完整用量可能超出所选日期。核对单日消耗请使用用量页。导出上限为 10,000 行，超过时会提示截断。
- **监听与备份**。目录监听注册失败时记录错误并重试。已有数据库需要迁移时，先创建包含 WAL 已提交内容的一致性备份，通过 SQLite 完整性快速检查后再迁移。
- **macOS**。Apple Silicon（ARM64）和 Intel（x86_64）共用一个通用 DMG。CI 挂载安装镜像并校验其中的应用主程序包含这两种架构。架构检查不覆盖真机启动或系统授权。

## 技术栈与安全架构

- **桌面运行时**：Tauri 2（`src-tauri/`），前端产物由 Vite 构建后交给桌面壳加载
- **本地存储与索引**：`rusqlite`（bundled SQLite），WAL 原子写入；扫描、查询与导出在 Rust 后端执行
- **安全边界**：
  - 严格离线 CSP；`src-tauri/capabilities/default.json` 仅授予主窗口最小本地权限
  - 渲染进程通过白名单 Tauri 命令调用后端；目录授权与导出目标由原生文件对话框或探测令牌签发，渲染进程不可传入任意磁盘路径
  - 调用窗口须为本地主窗口，并校验本地应用地址
  - 物理路径规范化与授权根目录校验，拦截跳出授权根目录的符号链接/重解析点
  - 数据库默认位于独立目录 `%LOCALAPPDATA%\AgentLensTauri\data\agentlens.db`（Windows）或 `~/Library/Application Support/AgentLensTauri/data/agentlens.db`（macOS 配置路径）
  - **绝不保存原始提示词、工具参数、命令输出、认证密钥或私有推理正文**
- **前端界面**：React 19 + TypeScript + Vite + 本地离线打包 ECharts，简体中文深蓝侧栏 + 明亮内容区

---

## 快速开始

前置条件：

- Node.js（用于安装前端与 `@tauri-apps/cli`）
- Rust 工具链（`src-tauri/Cargo.toml` 要求 `rust-version = "1.77"`）
- Windows：WebView2
- macOS：Xcode Command Line Tools（配置与构建方法见下文；**当前尚未在 macOS 实测**）

Windows PowerShell 可将下列 `npm` 替换为 `npm.cmd`。macOS 终端直接使用 `npm`。

### 1. 安装本地依赖

```bash
npm install
```

请在本仓库根目录执行。Windows 示例路径为 `D:\Projects\schemes\AgentLens`。

### 2. 类型检查与测试

```bash
npm run typecheck
npm run test:rust
```

`npm run test` 与 `npm run test:rust` 均对应 `cargo test --manifest-path src-tauri/Cargo.toml`。默认执行合成单元测试与合成集成测试。标记为 `#[ignore]` 的用例需单独运行，并使用**独立 QA 索引**，不要指向日常使用中的应用库。开发时测试方法见下文「开发时独立 QA 索引」。

### 3. 开发启动与构建

开发模式（Vite 热更新 + `tauri dev`）：

```bash
npm run dev
```

`npm start` 与 `npm run dev` 相同，均为 `tauri dev`。

构建桌面应用：

```bash
npm run build
```

`npm run build` 对应 `tauri build`。仅构建前端：

```bash
npm run build:renderer
```

### 4. 跨平台打包

Windows 安装包（NSIS）：

```bash
npm run package:win
```

macOS 本机构建命令（发布用的双架构构建见下方 GitHub Actions 说明）

```bash
npm run package:mac
```

通用打包（按当前系统目标）：

```bash
npm run package:tauri
```

`src-tauri/tauri.conf.json` 已配置打包目标 `nsis`、`app`、`dmg`。macOS 最低系统版本配置为 `10.15`，该配置不能视为已验证。

### 5. GitHub Actions 打包与发版

工作流文件：`.github/workflows/package.yml`。全局权限为 `contents: read`；仅发布任务提升为 `contents: write`，并使用仓库内置 `GITHUB_TOKEN`。无需配置签名密钥。

触发方式：

- 推送到 `main`，或在 Actions 页手动运行 `workflow_dispatch`：分别在 `windows-latest` 与 `macos-15-intel` 执行 `npm ci`、`npm run typecheck`，再调用现有脚本 `npm run package:win`（x64 NSIS）和 `npm run package:mac -- --target universal-apple-darwin`（同时包含 Intel 与 Apple Silicon 的 DMG）。成功后可在该次运行下载 artifact，保留 14 天。
- 推送版本 tag：格式为 `v主版本.次版本.修订号`，可选预发布后缀，例如 `v1.0.0`、`v1.0.1-beta.1`。工作流会校验 tag 字符集与语义化版本格式；通过后按 tag 去掉前缀的版本覆盖本次安装包所用的 Tauri 版本，不改仓库里的 `package.json`、`src-tauri/tauri.conf.json`、`src-tauri/Cargo.toml`。两平台都成功后，由单独的 Ubuntu 任务下载本次两个安装包、核对文件名与非空、生成 `SHA256SUMS.txt`，再创建一次 GitHub Release，并附带自动生成的说明。带 `-` 预发布标识的 tag 会标记为 prerelease。

发版步骤：

1. 确认要发布的提交已在远端，且版本号尚未作为同名 tag 或 Release 使用。
2. 创建并推送 tag，例如：`git tag v1.0.0` 然后 `git push origin v1.0.0`。预发布使用 `v1.0.1-beta.1` 这类名称。
3. 等待 `Package` 工作流完成。到仓库 Releases 页下载 Windows NSIS、macOS universal DMG 与 `SHA256SUMS.txt`。

限制：

- Windows 安装包未做 Authenticode 签名。macOS CI 将 `APPLE_SIGNING_IDENTITY` 设为 `-`，对应用做本地 ad hoc 签名，以便 Apple Silicon 运行；没有 Developer ID，也没有公证。Windows 可能出现 SmartScreen 提示，macOS 仍可能被 Gatekeeper 拦截，需由使用者自行允许打开。
- 同名 tag 若已有 Release，发布任务会失败退出，不会覆盖已有附件或说明。
- `main` 与手动运行只上传 artifact，不创建 Release。
- 源码中的应用版本仍以仓库配置为准；只有版本 tag 触发的安装包文件名与包内 Tauri 版本会改用 tag 版本。
- macOS 打包目标已写入配置并由 CI 构建 universal DMG；这不等于已在本地 macOS 完成运行与界面验收。
- Windows NSIS 对预发布版本号的兼容取决于 Tauri / NSIS 工具链。

---

## 用户指南

应用须在 Tauri 桌面窗口中运行。普通浏览器无法访问本地 SQLite 与受限文件授权接口。

1. 启动后打开侧栏页面：**总览**、**会话与时间线**、**用量分析**、**上下文对比**、**工具与技能**、**数据源与诊断**，以及可选增强 **Hook 辅助采集**、**账单导入**、**对照实验**、**托盘与提醒**。
2. 在「数据源与诊断」探测并授权本地目录。授权前仅检查路径与文件元数据，不解析未选目录。
3. 可选择最近 30 天（按文件修改时间）或全量扫描；支持试读、增量扫描、重建、暂停/恢复与移除索引。索引操作不修改或删除客户端原始文件。
4. 扫描完成后，在总览、会话、用量、上下文与工具页查看分来源结果。未知值显示为 `—`，不虚构为 0。用量分析页在筛选器下方展示「每日 Token 总消耗」：本地今日与当前筛选区间的可核实合计，以及按日期倒序的明细表（输入含缓存、输出、总消耗）。界面数字按最高档位显示为万或亿，不足 1 万仍为千分位整数；悬停或键盘聚焦可查看千分位精确值。无核算结果显示 `—`，明确 0 显示 0。记录数保持原始整数。明细始终按本地自然日列出，下方切换周/月聚合不会把每日表改成周或月。下方趋势图纵轴使用同一套单位，提示框仍显示精确值。
5. 证据抽屉仅在用户点击后按需回读脱敏纯文本；源文件变更则拒绝回读（`FILE_REPLACED`）。
6. 可导出当前筛选结果的 UTF-8 CSV / JSON，或导出不含数据库与完整路径的诊断包。导出内容不含原始正文。
7. P1 四个模块默认关闭。启用、预览、合并与退出后的收集边界见 [docs/P1使用指南.md](docs/P1使用指南.md)。

默认探测路径：

- Codex：`~/.codex/sessions`
- Cursor：`~/.cursor/projects`
- Antigravity Brain：`~/.gemini/antigravity/brain`
- Windows 另探测 Antigravity IDE `%APPDATA%/Antigravity` 与 CLI `%LOCALAPPDATA%/Antigravity`

Hook 客户端配置路径（与日志探测路径分开）：

- Cursor 全局：`~/.cursor/hooks.json`
- Antigravity 全局：`~/.gemini/config/hooks.json`
- Antigravity 项目级：`.agents/hooks.json`

---

## 数据路径

- Windows：`%LOCALAPPDATA%\AgentLensTauri\data\agentlens.db`
- macOS（配置路径，未实测）：`~/Library/Application Support/AgentLensTauri/data/agentlens.db`

Hook 队列与登记文件位于同一应用数据目录下的 `hooks/`。路径由 `src-tauri/src/lib.rs` 与 `src-tauri/src/hooks/paths.rs` 解析。

---

## 核心功能与口径保证

1. **三端目录探测与授权（FR-01 / AT-01）**：
   - 支持探测 `~/.codex/sessions`、`~/.cursor/projects`、`~/.gemini/antigravity/brain`（及 Windows 上 Antigravity IDE/CLI 独立路径），授权前仅检查路径与文件元数据，绝不解析未选目录。
   - 支持最近 30 天（按文件修改时间）或全量扫描切换、试读、增量扫描、重建、暂停/恢复与移除索引（绝不修改或删除客户端原始文件）。
2. **增量 JSONL 与 SQLite 事务游标（Section 6.3 / AT-08 / AT-10）**：
   - 二进制分块 UTF-8 读取，支持 BOM、CRLF/LF、多字节中文跨块；活动文件末尾半行不推进游标，补齐后精确计一次；单行超过 16 MiB 流式跳过并记录诊断；坏行跳过不阻塞后续行。
   - 基于物理文件标识实现换名续读不重算；文件截断或内容锚点变化自动新建代次并隔离重叠区间。
   - 批次事件与文件偏移游标在同一 SQLite 事务中原子提交；清理索引时记录 `purge_exclusions` 排除规则，重启后不自动复现。
3. **严格用量与质量口径（FR-02 / FR-06 / AT-02 / AT-03 / AT-04 / AT-11）**：
   - **Codex**：优先采信 `token_usage_record`，同请求 `event_msg/token_count` 仅对账不重复计入；`uncached = input - cache_read` 仅在 `0 ≤ cache ≤ input` 时推导。
   - **Cursor**：缺少时间与用量保持未知（`—`），不虚构日期、耗时或请求数；Cursor CLI `result` 事件的 `usage.inputTokens` / `outputTokens` / `cacheReadTokens` / `cacheWriteTokens` 四项单独展示、**不盲目相加**。
   - **Antigravity**：保留 `PLANNER_RESPONSE` 原始字段，**绝不套用 Codex 公式**；`CHECKPOINT` 仅保留核对（`counted = 0`）不参与步骤加总；支持 `truncated_fields` 截断标记。
   - 跨来源首页按来源分列，缺失端不计入缓存命中率分母。
   - **每日 Token 总消耗**：`query_usage` 在同一次查询中返回 `dailyTotals`。按使用记录 `time_utc` 转换到当前时区的本地自然日划分，不使用会话开始时间。只统计去重后 `counted = 1`、`scope = request`、非累计、语义为 `includes_cache` / `excludes_cache`，且同一行同时具备 `total_input_value` 与 `output_raw` 的主请求；逐条计算 `total_input_value + output_raw`，不再叠加缓存或推理。缺字段、未定日期的记录不计入，也不与其他行互相补齐。Cursor、Antigravity 等不可比来源，以及快照、累计记录不纳入该合计。
4. **会话时间线、工具配对与证据抽屉（FR-03 / FR-04 / FR-05 / AT-05 / AT-09）**：
   - 会话列表支持多维筛选、键盘导航、游标分页及未知值永远排最后排序。
   - 工具调用优先按 `call_id` 精确配对（兼容逆序到达）；缺少 `call_id` 的同名并发调用及孤立结果保持未关联，不虚构单次耗时。
   - 证据抽屉展示文件别名、代次、偏移、公式与质量标签；用户点击后才校验物理标识与锚点并按需回读脱敏纯文本（4 KiB / 上限 64 KiB），源文件变更则拒绝回读（`FILE_REPLACED`）。
5. **上下文对比、工具/技能与优化线索（FR-07 / FR-08 / FR-09 / FR-12 / AT-06 / AT-07）**：
   - 同会话双响应对比给出「净变化参考值 = 本次输入 − 上次输入 − 上次输出」，跨压缩、换模型、负值或语义不可比时自动降级为事件增量视图并隐藏占比图。
   - 区分 MCP / Shell / 文件 / 技能证据（严格区分「仅目录可见」与「明确读取/显式调用」），提供重复读取、大输出、错误重试与长期未读技能优化线索，支持规则独立开关与跳回证据。
6. **脱敏导出与无正文诊断包（FR-10 / FR-11 / AT-09）**：
   - 支持导出当前筛选结果的 UTF-8 CSV（自动转义 `= + - @ \t \r` 防止公式注入）与 JSON（保留 UTC 与本地时区、脱敏策略和缺失统计），严禁包含原始正文；支持导出不含数据库与完整路径的诊断包 JSON。
7. **P1 可选增强（FR-13 / FR-14 / FR-15 / FR-16）**：
   - Hook、账单、对照实验与托盘默认关闭。Hook 只提供配置预览与手动合并；当前无法验证本机客户端版本，安全安装保持关闭。
   - 退出主程序后，若客户端配置中仍保留本工具命令片段，收集器仍会写入本地队列。停止收集需移除这些片段。详见 [docs/P1使用指南.md](docs/P1使用指南.md)。

---

## 开发时独立 QA 索引

开发与验收使用独立 QA 索引，避免写入日常库。`AL_QA_DB` 必须是独立 QA 索引的绝对路径。账单 QA 另需 `AL_QA_CSV`。

`real_qa_incremental_scan_and_query_timings` 对独立 QA 数据库做增量写入，并只读原始来源：

```bash
cargo test --manifest-path src-tauri/Cargo.toml --test parity -- --ignored --exact real_qa_incremental_scan_and_query_timings
```

只读打印独立 QA 索引中的逐日日期与输入/输出合计，便于本机对账（不要指向日常使用中的应用库）：

```bash
cargo test --manifest-path src-tauri/Cargo.toml --lib --locked qa_print_daily_token_totals -- --ignored --nocapture
```

P1 库内 ignored 用例合并为一条命令。`--exact qa_短名` 会漏掉带模块路径的测试：

```bash
cargo test --manifest-path src-tauri/Cargo.toml --lib --locked -- --ignored --test-threads=1 --nocapture
```

Hook 收集进程隔离测试自行建立临时目录，无需设置 `AGENTLENS_HOOK_TEST_ROOT`。先构建前端，禁止并发打包和压测：

```bash
npm run build:renderer
cargo test --manifest-path src-tauri/Cargo.toml --release --features custom-protocol,qa-hook --test hook_process -- --ignored --nocapture
```

完成后用 `npm run package:win` 或 `npm run package:mac` 重新构建不含测试开关的发行包。

上述命令只描述开发时方法。本文不填写未在本文档编写过程中重新跑出的测试数字。

---

## 当前验证范围

- Windows：工程可按上文命令构建与启动。界面页面以当前侧栏为准。
- macOS：构建目标、数据路径、托盘菜单栏与 `npm run package:mac` 已写入配置和文档，**尚未在 macOS 本机验证**。
- Hook：当前无法验证本机 Cursor / Antigravity 版本，界面只提供预览与手动合并，**不执行自动安装**。

历史验收报告保持原文，不在本 README 中改写。

---

## 已知限制与后续演进

1. **本地 Token 估算口径**：由于完全离线且未内置各供应商私有分词器词表，上下文分类估算采用 `utf8_char_approx_v1` 并显式标注 `≈`，不覆盖源端报告值。
2. **Antigravity 与 Cursor 用量语义**：在未取得客户端官方增量/缓存包含口径实测证实前，Antigravity 保持源端原始步骤视图且禁用加减公式；Cursor CLI `result` 四项字段独立列示不合并。
3. **macOS**：构建目标、数据路径与打包命令已写入配置和文档，尚未在 macOS 本机验证。
4. **界面兼容**：`src-tauri/tauri.conf.json` 中 `app.security.freezePrototype` 当前为 `false`。Windows 上该项为 `true` 时启动后界面白屏；关闭后页面可打开。CSP、本地调用白名单及其他安全配置保持原样。
5. **Hook 版本验证**：版本选项标注为待本机样本验证。未完成本机验证前，只提供手动合并及检查清单。

迁移细节见 [docs/Tauri迁移说明.md](docs/Tauri迁移说明.md)。P1 操作见 [docs/P1使用指南.md](docs/P1使用指南.md)。
