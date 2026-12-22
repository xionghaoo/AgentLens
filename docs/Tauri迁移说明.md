# AgentLens Tauri 迁移说明

当前工程为 **Rust Tauri 2 + rusqlite**。前端为 React 19 + TypeScript + Vite。P1 四个可选模块已接入同一桌面壳，默认关闭。

## 当前架构

| 项目 | 实现 |
| --- | --- |
| 桌面壳 | `src-tauri/`，Tauri 2 |
| 本地数据库 | `rusqlite`（bundled） |
| 后端执行 | Rust 命令与后台扫描 |
| 渲染桥接 | `src/renderer/tauriBridge.ts` 与 `src/renderer/api/p1.ts` 白名单 invoke |
| 开发启动 | `npm run dev` / `npm start` → `tauri dev` |
| Windows 打包 | `npm run package:win` → NSIS |
| macOS 打包 | `npm run package:mac` → `.app` / `.dmg`（配置已写，未实测） |
| 数据目录 | `AgentLensTauri` |

`src-tauri/tauri.conf.json` 中开发地址为 `http://localhost:5173`，构建前执行 `npm run build:renderer`，产物目录为 `../dist`。

## 依赖

来自 `package.json` 与 `src-tauri/Cargo.toml`：

- 前端运行时：`react`、`react-dom`、`echarts`
- 构建与桌面 CLI：`vite`、`typescript`、`@tauri-apps/cli` `^2.5.0`
- Rust：`tauri` 2、`rusqlite` 0.37（`bundled`）、`rust-version = "1.77"`
- P1：`csv`、`chrono-tz`、`tauri` tray-icon、`tauri-plugin-notification`

系统前置：

- Node.js、Rust 工具链
- Windows：WebView2
- macOS：Xcode Command Line Tools（仅配置与构建方法，尚未实测）

## 兼容性说明

当前文档编写所依据的实测环境为 **Windows**。macOS 构建目标、图标与最低系统版本 `10.15` 已写入 `tauri.conf.json`。尚未在 macOS 完成构建、运行或界面回归，不能视为已验证。

- `src-tauri/tauri.conf.json` 中 `app.security.freezePrototype` 为 `true` 时，Windows 启动后界面白屏。
- 将该项设为 `false` 后，页面可打开。当前配置值为 `false`。
- CSP、本地调用白名单及其他安全配置保持原样，仅关闭 `freezePrototype`。

本文不填写会话样本数、测试通过数或其他未在本次文档更新中重新核对的数字。历史验收报告保持原文。

## 测试

```bash
npm run test:rust
```

对应 `cargo test --manifest-path src-tauri/Cargo.toml`。

开发时使用独立 QA 索引，不要指向日常应用库。`AL_QA_DB` 必须是绝对路径。账单用例使用 `AL_QA_CSV`。

`real_qa_incremental_scan_and_query_timings` 对独立 QA 数据库做增量写入，并只读原始来源：

```bash
cargo test --manifest-path src-tauri/Cargo.toml --test parity -- --ignored --exact real_qa_incremental_scan_and_query_timings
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

类型检查：

```bash
npm run typecheck
```

## 跨平台构建步骤

Windows PowerShell 可将 `npm` 替换为 `npm.cmd`。macOS 终端直接使用 `npm`。

```bash
npm install
npm run build:renderer
npm run test:rust
npm run package:win
```

- 开发调试：`npm run dev`（Vite + `tauri dev`）。`npm start` 同样启动 `tauri dev`。
- 完整构建：`npm run build`（`tauri build`）。
- Windows 安装包：`npm run package:win`，产物为 NSIS。
- macOS 安装包（需在 macOS 本机执行，当前未实测）：`npm run package:mac`，产物为 `.app` / `.dmg`。
- 通用打包：`npm run package:tauri`。

`tauri.conf.json` 打包目标为 `["nsis", "app", "dmg"]`。

## 独立数据库位置

- Windows：`%LOCALAPPDATA%\AgentLensTauri\data\agentlens.db`
- macOS（配置路径，未实测）：`~/Library/Application Support/AgentLensTauri/data/agentlens.db`

路径由 `src-tauri/src/lib.rs` 解析：Windows 使用本地应用数据目录，macOS 使用 `dirs::data_dir()`，再拼接 `AgentLensTauri/data/agentlens.db`。

## P1 模块

| 模块 | 页面 | 后端 | 默认 |
| --- | --- | --- | --- |
| Hook 辅助采集 | `HooksPage.tsx` | `src-tauri/src/hooks.rs` 与 `hooks/*` | 关闭 |
| Cursor 账单导入 | `BillingPage.tsx` | `src-tauri/src/billing.rs` | 关闭 |
| 对照实验 | `ExperimentsPage.tsx` | `src-tauri/src/experiments.rs` | 关闭 |
| 托盘与提醒 | `TrayPage.tsx` | `src-tauri/src/tray.rs` | 关闭 |

Hook 配置路径：

- Cursor 全局：`~/.cursor/hooks.json`
- Antigravity 全局：`~/.gemini/config/hooks.json`

当前无法验证本机客户端版本，Hook 只提供预览与手动合并，不执行自动安装。主程序退出后，客户端配置中若仍保留本工具命令片段，收集器仍会写入本地队列；停止收集需按删除清单移除这些片段。

操作细节见 [P1使用指南.md](P1使用指南.md)。

## 尚未完成

- **macOS 未验证**：仅保留配置与构建方法。
- **Hook 本机版本未验证**：安全安装保持关闭。
