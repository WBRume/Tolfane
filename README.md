<h1 align="center">Tolfane</h1>

<p align="center">
  <strong>用 AI 开发功能、排查故障，并在同一个任务里协作、并行验证、专家验收与接手代码。</strong>
</p>

<p align="center">
  <img alt="Python 3.10+" src="https://img.shields.io/badge/Python-3.10%2B-3776AB?logo=python&amp;logoColor=white">
  <img alt="FastAPI 0.115.6" src="https://img.shields.io/badge/FastAPI-0.115.6-009688?logo=fastapi&amp;logoColor=white">
  <img alt="Vue 3.5" src="https://img.shields.io/badge/Vue-3.5-4FC08D?logo=vuedotjs&amp;logoColor=white">
  <img alt="TypeScript 5.9" src="https://img.shields.io/badge/TypeScript-5.9-3178C6?logo=typescript&amp;logoColor=white">
  <img alt="Node.js 22.12+" src="https://img.shields.io/badge/Node.js-22.12%2B-5FA04E?logo=nodedotjs&amp;logoColor=white">
  <img alt="PostgreSQL 18" src="https://img.shields.io/badge/PostgreSQL-18-4169E1?logo=postgresql&amp;logoColor=white">
</p>

<p align="center">
  <img alt="Status: internal preview" src="https://img.shields.io/badge/status-internal%20preview-yellow">
  <a href="LICENSE"><img alt="License: Apache 2.0" src="https://img.shields.io/badge/License-Apache%202.0-blue"></a>
</p>

<p align="center">
  <a href="#核心能力">核心能力</a> ·
  <a href="#典型工作流">典型工作流</a> ·
  <a href="#快速开始">快速开始</a> ·
  <a href="#文档导航">文档导航</a> ·
  <a href="#当前边界">当前边界</a>
</p>

---

## 项目简介

Tolfane 是一个围绕**研发协作与过程可追溯**构建的 AI 工程平台，将需求审阅、资产白板、多人任务会话、本地 IDE 协同、多人并行验收与排障沉淀整合在同一套工作流中。

支持 **Web 和 Tauri 2 桌面端**；统一接入 **Claude Code、OpenCode、DSH**（支持扩展新 Agent）。

> **项目状态**：当前为开发中的内部预览项目，适合小团队试用与功能验证，尚不保证生产环境的完整性和稳定性。
>
> **Agentic 实现说明**：当前很多功能直接调用 Claude Code、OpenCode、DSH 等底层编码 Agent，主要通过提示词和流程串联验证业务流程，尚未按完整的 Agent 架构建设。面向真实业务场景，应按业务职责设计独立的专用 Agent，按需调用底层编码 Agent 的执行能力。

---

## 核心能力

### 需求审阅与多人协作
- **多人任务会话**：支持协作预输入、消息与代码 Diff 批注、运行中引导、确认回执及分享链接；长对话支持轮次导航、未读续读与决策标记。
- **原文画布审阅**：在线渲染 `.docx` / Markdown 需求原文并划词讨论，支持批量生成文档联合修订提案并原位应用。
- **需求验收与资产白板**：覆盖需求归档、拆分评审、责任流转与结项验收；支持列表与无限画布白板管理工作区资产，并查看成员工作负载。

### 本地 IDE 协同与并行开发
- **本地协同**：桌面端连接服务端任务，继续在本机 IDE 改代码并按需交接、接收结果、备份处理冲突，支持从 Diff 一键跳转 **VS Code / IntelliJ IDEA / PyCharm** 指定行。
- **并行开发与专家验收**：多人并行改动同一仓库分支时，后台持续联合验证且各自仍只交付独立改动；出现业务互斥或跨文件行为偏差时，路由专家在「冲突验收」中选型或定标，确认后自动续跑对齐。

### 问题定位与桌面体验
- **排障与经验沉淀**：匹配诊断规程分阶段推进排查并人工审批，将排障过程归档为结构化案例并提炼可复用规程。
- **桌面工作台与可视化**：提供多标签与跨窗口漫游、置顶任务浮窗、独立绘图板、语音转文字输入，以及 2.5D 代码沙盘与 3D 近期任务视图。

### 平台治理与运维
- **节点与运维管理**：支持同机与远程执行节点；管理中心提供存储监控与清理、任务休眠、实时作业队列与用户/建区权限管理。
- **扩展与通知**：支持团队 Skills 复用、全文与向量混合检索、成果在线预览与导出、OAuth 登录，以及站内信、桌面提醒与 Webhook 通知。

---

## 典型工作流

### 功能开发与并行交付
1. **需求审阅**：创建工作区并上传需求文档，团队在原文画布讨论修订、完成拆分评审并指派责任人。
2. **协作推进**：关联需求创建任务，多人通过协作预输入、引导、分享链接与决策标记共同推进。
3. **本机协同与验收**：在桌面端开启**本地协同**于 IDE 调试改代码；多人并行改动遇分歧时由专家裁决并自动对齐，最终仍由开发者在本地 `git push` 并通过 GitLab / GitHub MR 与外部 CI 合入。[本地协同](apps/web/README.md#本地协同) · [并行协同部署](services/control/README.md#并行开发协同与-opencode-插件部署)
4. **审阅收尾**：查看计划文档与人机差异、预览/导出交付产物，上传结项证据完成需求验收。

### 问题定位与沉淀
1. **匹配规程**：创建问题定位任务并提交日志或异常现象，平台推荐匹配的分析指引型诊断规程。
2. **分阶段排查**：按探针采证、假说实验、症状复现与补丁回归分阶段推进，并由人工审批关键结论。
3. **案例复用**：沉淀结构化排障案例，并通过后台提炼新规程草案持续复用。[诊断规程说明](services/control/app/domains/diagnosis_playbook/README.md)

---

## 工程目录

| 位置 | 用途 |
| --- | --- |
| [apps/web](apps/web/README.md) | 浏览器和桌面共用的 Vue 界面 |
| [apps/desktop](apps/desktop/README.md) | 原生窗口、本机资源与本地协同 |
| [services/control](services/control/README.md) | Python API、业务数据、审批和 Agent 调度 |
| [services/workspace-agent](services/workspace-agent/README.md) | Rust 执行节点，管理 Git、工作区、联合开发和独立交付 |
| [crates/workspace-core](crates/workspace-core) | 桌面和节点共用的文件路径、技能与会话处理 |
| [contracts](contracts) | 跨端数据结构、校验规则和节点命令 |
| [integrations/workspace-joint](integrations/workspace-joint) | OpenCode 插件和静态命令包装器 |

[执行节点重构与实机验收](docs/architecture/workspace-agent-delivery.md) 收录模块边界、构建检查、XFS 实测和客户端验收记录。

## 快速开始

根目录管理 Cargo 和 npm 工作区。使用稳定版 Rust 和 Node.js 22.12 以上版本。控制面的 MockJS 单独安装，运行 `npm ci --prefix services/control`。在 Windows 可用 `powershell -File tools/dev.ps1 check` 检查命令入口。准备好数据库、Redis 和开发配置后，`start.bat` 默认启动节点、控制面和 Web，`close.bat` 按记录的 PID 与启动时间关闭对应进程。也可按需使用 `start.bat desktop`、`start.bat node control` 或 `close.bat web`。桌面开发会自行启动 Vite。连接远程环境时只启动桌面端。

### 本机开发

准备 **Python 3.10+、Node.js 22.12+、PostgreSQL 18（`pg_jieba`、`pgvector`）、Redis、Git**，以及至少一个可用 Agent（Claude Code / OpenCode / DSH）。

1. 按[后端启动指南](services/control/README.md#首次启动)准备数据库与 Redis、执行迁移并启动单进程 API。
2. 在新终端启动前端：

   ```powershell
   npm ci
   npm run dev
   ```

3. 访问 [http://localhost:5173](http://localhost:5173) 注册登录（首个账号为管理员），在系统配置完成 Agent 连接校验即可使用。

> 使用本机 Agent 资源、本地协同、任务浮窗或绘图板时，将 `npm run dev` 换为 `npm run dev:desktop`。桌面端使用系统 WebView，文件、窗口、Git、离线识别调度和本地协同由 Rust 执行。打包执行 `npm run build:desktop -- --bundles nsis`。构建与验收见[前端与桌面指南](apps/web/README.md)。

### Docker 部署

按 [Docker 部署指南](deploy/docker/README.md)启动 PostgreSQL 18、Redis、单进程 API 与 Nginx Web，默认访问 [http://localhost:8080](http://localhost:8080)；Agent 连接与远程执行节点按文档单独配置。

---

## 文档导航

| 文档 | 什么时候看 |
| --- | --- |
| [后端启动与开发](services/control/README.md) | 首次安装、Agent 配置与扩展、托管存储、远程节点、并行协同 OpenCode 插件部署与排错 |
| [前端与桌面客户端](apps/web/README.md) | Web 和 Tauri 2 开发、本地协同、桌面打包与语音输入 |
| [Docker 部署](deploy/docker/README.md) | 容器编排、Agent 连接、数据持久化与更新排错 |
| [全局搜索部署](deploy/search/README.md) | PostgreSQL 混合检索、Elasticsearch 配置与回填 |
| [诊断规程](services/control/app/domains/diagnosis_playbook/README.md) | 案例晋升、分析指引与分阶段审批流程 |
| [OpenCode 真实恢复验收](services/control/tests/live_opencode/README.md) | 断流恢复与进程重启回归验证 |
| [数据库迁移](services/control/alembic/README.md) | 升级数据库结构或编写迁移脚本 |

---

## 当前边界

- **本地协同与本机资源依赖桌面端**：浏览器支持服务端任务、差异审阅与冲突验收；本地协同仅适用于服务器研发任务，本机 Agent 资源需在桌面端配合内网配置启用，见[本机 Agent 资源](services/control/README.md#本机-agent-资源)。
- **并行开发协同部署要求**：需配置独立的 Linux 执行节点并启用 OpenCode 插件，详见[并行开发协同与 OpenCode 插件部署](services/control/README.md#并行开发协同与-opencode-插件部署)。
- **诊断规程仅保留分析指引**：仅提供分析指引与分阶段人工审批，不包含独立物理实验执行器。
- **部分知识页面仍在建设**：工作区资产「知识库」及知识中心部分子页面目前为占位页。
- **API 需单进程运行**：请勿直接增加 API worker 或容器副本；分离仓库与执行负载请部署独立执行节点，见[服务端工作区存储](services/control/README.md#服务端工作区存储)。

---

**技术栈**：FastAPI · SQLAlchemy · Alembic · Vue 3 · TypeScript · Pinia · Tauri 2 · Rust · PostgreSQL 18 · Redis

**许可证**：[Apache License 2.0](LICENSE)
