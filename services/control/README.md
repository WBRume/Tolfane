# Tolfane 后端启动与开发

[项目首页](../../README.md) · [全部文档](../../README.md#文档导航) · [前端与桌面](../../apps/web/README.md) · [Docker 部署](../../deploy/docker/README.md)

后端提供任务与 Agent 执行、工作区与资产、案例与诊断规程、API Mock、搜索和实时协作接口。

## 升级到按业务域命名的版本

使用现有数据库原名。停止旧版 API 和作业进程后，使用新版本在 `services/control/` 执行 `python -m alembic upgrade head`，再一起启动新版 API、工作区服务和作业进程。迁移 `bc87f31e4a02` 在 PostgreSQL 内重命名 81 张表、相关索引及约束，保留原记录、外键和对象编号。表重命名需要排他锁。回退该版本时先停止新进程，执行 `python -m alembic downgrade 8fe49610a2db`，再切回旧版代码。

Agent 执行模式使用 `AGENT_CLI_MODE`，默认 `real`。分布式锁的默认前缀为 `workspace`。同一部署的 API 和作业进程必须使用相同的 `DISTRIBUTED_LOCK_KEY_PREFIX`。多个部署共用 Redis 时分别配置独立的前缀。

## 首次启动

以下命令从仓库根目录开始，使用 Windows PowerShell。需要 Python 3.10+、PostgreSQL 18（pg_jieba、pgvector）、Redis 和 Git；Linux 部署可使用 [Docker](../../deploy/docker/README.md)，镜像已处理 Windows 专用依赖。

### 1. 安装依赖

```powershell
python -m venv .venv
.\.venv\Scripts\Activate.ps1
python -m pip install -r services/control/requirements.txt
cd services/control
Copy-Item .env.example .env
```

已有 `.env` 时保留现有文件，只补充新增配置。以下后端命令均在 `services/control/` 目录和该虚拟环境中执行。

### 2. 准备数据库和 Redis

先启动带 pg_jieba 与 pgvector 的 PostgreSQL 18，以及 Redis。在 PostgreSQL 中创建一个空的 UTF-8 业务库，例如 `workspace_db`。数据库迁移会创建扩展和业务表。运行迁移的账号需要在目标库安装扩展的权限，也可由数据库管理员预装两个扩展到 `public`。

编辑从[配置模板](.env.example)复制得到的本地 `.env`，至少核对以下项目：

| 配置 | 填写内容 |
| --- | --- |
| `DB_HOST`、`DB_PORT`、`DB_USER`、`DB_PASSWORD`、`DB_NAME` | 本机数据库的地址、账号和库名 |
| `JWT_SECRET_KEY` | 自己生成并持久保存的随机密钥，替换模板值 |
| `REDIS_URL`、`REDIS_PASSWORD` | Redis 地址和密码；无认证时密码留空 |
| `DISTRIBUTED_LOCK_BACKEND` | 模板使用 `redis`；消息撤销等操作依赖它 |
| `AGENT_BACKEND` | 默认 `opencode`（需 **OpenCode v2.x 最新版，不兼容 v1.x**）；`dsh` 待适配；`claude-code` 已废弃 |
| `OPENCODE_SERVER_URL`、`OPENCODE_SERVER_USERNAME`、`OPENCODE_SERVER_PASSWORD` | OpenCode v2.x 服务地址与 HTTP Basic 凭据（模板默认 `http://127.0.0.1:4097`；未启认证时密码留空） |

可用 `python -c "import secrets; print(secrets.token_urlsafe(48))"` 生成 JWT 密钥。不要提交 `.env` 或凭据。

全局搜索默认使用业务库内的 PostgreSQL 全文检索和向量索引。填写向量服务凭据后，任务、消息、案例和诊断规程均支持混合检索。搜索分页需要 Redis。配置见[全局搜索部署](../../deploy/search/README.md)。

### 3. 迁移并启动

启动 API 前，先启动[执行节点](../workspace-agent/README.md)。同机部署也需要设置 `WORKSPACE_AGENT_URL`、`WORKSPACE_AGENT_TOKEN`、`WORKSPACE_NODE_ID`、`WORKSPACE_STORAGE_STRATEGY`。API 启动时会用管理凭证核对节点身份与存储策略。使用仓库根目录的 `start.bat node control` 可同时启动两个进程。

```powershell
python -m alembic upgrade head
python -m uvicorn app.main:app --host 127.0.0.1 --port 8000 --workers 1
```

已有数据库应先备份再升级。保持单 worker，启动时不要加 `--reload`，以免自动重载中断任务和 CLI 会话。需要远程访问时改为 `--host 0.0.0.0`，并同步配置前端地址、CORS 与网络访问范围。

检查 [存活状态](http://localhost:8000/health)、[就绪状态](http://localhost:8000/health/ready) 和 [API 文档](http://localhost:8000/docs)，再按[前端指南](../../apps/web/README.md#开发)启动页面。首个注册账号自动成为管理员，可进入系统配置管理 Agent 等连接。

## 配置 Agent

当前全部新特性（领域工具绑定、实时表单确认、运行中引导、远程断流恢复与并行开发协同等）均基于 **OpenCode v2.x** 构建；平台初始配置默认使用 `opencode`。模型能否使用取决于对应 Agent 服务的配置和授权。

| Agent | 状态 | 并发协同支持 | 准备工作 | 环境配置 |
| --- | --- | --- | --- | --- |
| **OpenCode** | **默认 / 推荐** | ✅ **已支持**（需 `workspace-joint` 插件） | 安装并启动 **OpenCode v2.x（最新 `v2.x.x` 版本，不兼容 `v1.x`）** 服务（如 `opencode serve`）并配置可用模型；启用多人并行开发协同时还需部署 `workspace-joint` 插件，见[并行开发协同与 OpenCode 插件部署](#并行开发协同与-opencode-插件部署) | `AGENT_BACKEND=opencode`（默认）、`OPENCODE_SERVER_URL`；开启认证时填写 `OPENCODE_SERVER_USERNAME` / `OPENCODE_SERVER_PASSWORD` |
| **DSH** | **待适配** | ❌ 暂不支持（待适配） | 准备可访问的 DSH Web Host 服务与可用模型；当前仅支持基础多轮会话，领域工具绑定、并发协同与近期新特性尚未适配，计划后期适配 | `AGENT_BACKEND=dsh`、`DSH_SERVER_URL`；按服务要求填写 `DSH_BROWSER_TOKEN` / `DSH_BROWSER_COOKIE` |
| **OpenAI Codex（`codex-rs`）** | **规划中** | 🗓️ 计划通过 `codex-rs` 薄拦截层适配 | 尚未合入当前版本；规划先对接官方 `codex app-server` 支持常规远端任务，再基于开源 `codex-rs` 适配并发协同（见下文计划） | 规划中 |
| **Claude Code CLI** | **已废弃** | ❌ 不支持 | 仅保留历史兼容，不再作为默认引擎且不再适配新特性；若旧环境仍需兼容，需在运行 Tolfane 后端的机器安装并完成 CLI 登录或 API 授权 | `AGENT_BACKEND=claude-code`、`CLAUDE_CLI_PATH=claude` |

> **OpenCode 版本要求**：后端连接探针会访问 `GET /api/info` 并校验返回版本以 `2.` 开头；使用 `v1.x` 会直接校验失败并报 `OpenCode 2.x is required`。请务必安装当前最新的 `v2.x.x` 版本（例如 `npm i -g @opencode/cli` 或 `curl -fsSL https://opencode.ai/v2/install | bash`）。

模板中的 OpenCode / DSH 地址分别为 `http://127.0.0.1:4097`、`http://127.0.0.1:3080`，需改成实际地址。地址必须能从后端进程访问；容器内的 `127.0.0.1` 指向容器自身。

管理员也可在系统配置中管理受支持的功能和连接，已保存的配置会覆盖对应环境默认值。任务使用其绑定的 Agent；修改平台默认值不会自动迁移既有任务。

### OpenCode / DSH 服务切换

系统配置先验证新地址的连接、认证和协议（OpenCode 会校验 `v2.x` 协议版本；DSH 处于待适配状态），通过后保存并推进对应 Agent 的地址版本。后续派发使用新配置，已派发的作业继续关联原执行服务。Tolfane 展示已保存的聊天历史、作业结果和产物，Agent 上下文由 OpenCode 或 DSH 管理。备份、恢复和验证由运维人员在 Agent 侧完成。

1. **清点未结束作业。** 在原服务上等待作业完成，或请求停止并确认结果。队列中心显示「旧服务不可达，执行结果未知」时，作业记录、已知进度和原服务关联会保留。原服务恢复后先核对结果，确认仍在运行时再停止。确认旧作业已结束或已停止前，同一工作区暂停派发替代作业。其他工作区可以使用新服务。
2. **按 Agent 备份会话数据。** 以旧实例运行账号和实际部署配置为准，容器部署需核对挂载的持久化卷。

   - **OpenCode**：备份实际使用的会话数据库和关联的持久化数据。使用 SQLite 时，服务在线期间应通过 SQLite 的备份机制获取一致快照。只需保留指定会话时，也可使用部署版本支持的原生会话导出与导入。 [OpenCode 数据位置](https://opencode.ai/docs/cli/paths) · [会话命令](https://opencode.ai/docs/cli/commands/#session) · [SQLite 备份说明](https://www.sqlite.org/backup.html)
   - **DSH**：备份实际配置的完整会话存储目录，保留按工作目录和会话 ID 组织的目录结构，以及会话目录内的持久化文件。使用 JSONL 持久化时，以部署配置指定的会话根目录为准。 [DSH 会话持久化说明](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/session/session-persistence-jsonl/README.md)

3. **记录运行环境。** 记录 Agent 版本、启动配置和工作目录映射。更换主机时，另行备份工作区的未提交改动及需要保留的本地文件。
4. **在目标服务验证后再下线旧服务。** 从 Tolfane 后端验证新地址和认证可用，在目标 Agent 上确认所需会话能按原 ID 打开、会话归属正确且工作目录匹配，并确认未结束作业已收尾。
5. **续接任务。** 地址切换后，打开存量任务时会在发送前核验原会话，并分批检查同一 Agent 地址版本下的其他存量会话。通过结果按原会话 ID 和工作目录保存，可在后续打开和发送时复用。在当前版本上新建的会话由实际创建确认，无需补查。原会话确认不可用时，任务保留历史，选择「新建会话」后才能发送。若在同一地址补恢复了原会话，刷新任务页面即可重新核验。手动新建时请补充所需背景，首条请求只使用本次输入。查询超时、服务不可达或认证失败时保留原会话关联，发送遇到这类异常时走普通会话中断流程。

### 接入新的 Agent

实现 [AgentBackend](app/agents/contract.py) 的执行、停止和资源释放接口，以及 `bind_tools(request, tools)` 异步上下文管理器。在应用启动时通过 [register_backend](app/agents/registry.py) 注册；内置接入入口是 [adapters/register_all](app/agents/adapters/__init__.py)。注册后，工作区选项、平台配置、连接测试和模型选择读取同一份元数据，不需要在业务 domain 或前端增加 Agent 名称分支。

`tools` 遵循 [AgentToolContext](app/agents/tools.py)：`definitions` 提供工具名、说明和 JSON Schema，`await tools.invoke(name, arguments, call_id)` 返回 `AgentToolResult(data, is_error)`。Adapter 将定义交给 Agent，并把每次调用结果送回同一模型回合；校验失败允许模型修正参数。MCP Adapter 可复用 [serve_tools](app/agents/tool_transports/mcp.py)，原生工具 Adapter 直接绑定回调，无需启动 HTTP 服务。

聊天工具事件由 Adapter 归一化为 `tool_use` / `tool_result`，两者使用相同的 `tool_use_id`。可选的 `tool_kind` 和 `mcp_server` 用于分类，`AgentEvent.time` 可提供带时区的事件时间。缺少扩展字段时仍按通用工具记录，时间回退为服务端接收时间。任务历史接口可用 `log_session_turn_id`、`log_page` 和 `log_limit` 查询一轮内的终端事件。

```python
register_backend(
    "my-agent",
    MyAgentAdapter,
    label="My Agent",
    settings=(
        AgentSetting(
            "server_url",
            ConfigField(
                "my_agent_url",
                "服务地址",
                "MY_AGENT_URL",
                "url",
                default_value="http://127.0.0.1:9000",
            ),
        ),
        AgentSetting(
            "api_key",
            ConfigField(
                "my_agent_key",
                "访问密钥",
                "MY_AGENT_KEY",
                "secret",
            ),
        ),
    ),
)
```

`AgentSetting` 来自 `app.agents.registration`，`ConfigField` 来自 `app.domains.system_config.services.config_fields`。字段同时用于环境默认值、加密保存、脱敏展示、连接测试与构造参数映射；新增字段无需修改全局 `Settings`。`model_format="provider/model"` 可声明模型标识格式，否则由 Adapter 接收不透明模型名。带凭据热更新逻辑的 Adapter 可通过 `runtime_kwargs` 配置运行实例；配置草稿测试使用独立参数，不覆盖运行配置。

工具绑定必须限制在本次调用，隔离会话权限，并在成功、失败、超时及取消时清理；运行结束后的调用由领域执行器拒绝。领域工具只确认业务产物通过校验，现有业务服务负责落库。新 Adapter 默认声明工具绑定能力，未实现 `bind_tools` 会在注册时失败。既有 DSH（待适配）与 Mock 明确声明不支持领域工具绑定，普通会话仍可使用；OpenCode v2.x 当前支持本机直连 MCP 及经 `workspace-agent` 中继的托管目录 MCP 接入。

接入回归可参考 [原生 Adapter 契约测试](tests/agents/test_tool_registration.py)，其中验证了注册后执行现有领域回合、校验修正、重复提交、并发隔离、退出撤销，以及配置保存和连接草稿隔离。

### 本机 Agent 资源

本机资源任务由 Tauri 2 客户端创建，使用桌面内置资源服务。服务器必须能访问客户端所在内网，需要配置：

```dotenv
LOCAL_RESOURCES_MODE=intranet
LOCAL_RESOURCES_ENCRYPTION_KEY=<持久保存的 Fernet 密钥>
LOCAL_RESOURCES_ALLOWED_NETWORKS=<允许访问的客户端网段>
```

密钥可用 `python -c "from cryptography.fernet import Fernet; print(Fernet.generate_key().decode())"` 生成；API 和 worker 使用同一密钥。修改环境后重启后端，Docker 需重建容器配置。客户端会按需启动资源服务，无需另外安装宿主程序。服务器任务的本地代码同步见[本地协同](../../apps/web/README.md#本地协同)。

## 其他配置

### 服务端工作区存储

托管工作区在同机和远端均使用独立的 Rust 进程。先按[节点指南](../workspace-agent/README.md)安装 Git、创建数据目录并启动执行节点。控制面配置 `WORKSPACE_AGENT_URL`、`WORKSPACE_NODE_ID`、`WORKSPACE_STORAGE_STRATEGY` 和独立管理凭证 `WORKSPACE_AGENT_TOKEN`。控制面只需要访问节点的私网地址。代理要允许 WebSocket 升级及持续输出，不要缓冲进度流。

控制面负责用户、任务、编排和审批。节点独占 Git、工作树、快照、协同对象和原件。控制面临时接收文件使用 `WORKSPACE_TRANSFER_TEMP_DIR`，该目录须允许 API 服务账号写入。配置 `WORKSPACE_HIBERNATE_ENABLED` 和 `WORKSPACE_HIBERNATE_IDLE_HOURS` 可让后台作业回收空闲任务。

### 并行开发协同与 OpenCode 插件部署

**当前 Agent 支持程度**：并行开发协同（并发协同）目前**仅支持 OpenCode v2.x**。该能力依赖插件对全量读写/搜索/Shell 工具进行事务包裹（`/joint/begin` → 执行 → `/joint/end` 或异常 `/joint/abort`）、写前参数自动 rebase 重写、未受管工具 fail-closed 拦截以及按目录将 Shell 替换为 `joint-bash` 沙箱；**DSH（待适配）** 与 **Claude Code CLI（已废弃）** 当前均不支持并发协同。

[联合开发部署要求](../workspace-agent/README.md#opencode-联合开发)包括 XFS 实盘检查、非特权 systemd 服务、静态命令包装器和单独插件凭证。插件只处理联合任务目录。控制面打开会话前检查插件状态，未激活时拒绝执行。用户在同一工作区启动多个任务即可进入联合开发。每个任务自己的写入单独记录，本地协同只接收该任务获准交付的版本。

#### 后续 `codex-rs`（OpenAI Codex）支持计划

计划基于 OpenAI 官方开源的 Rust 版 Codex（`openai/codex` / `codex-rs`，Apache-2.0）分两阶段接入，核心复用既有 `workspace-agent` 节点与 `/joint/*` 协同协议：

1. **阶段 1：常规远端任务接入（`codex app-server`）** — 以 `codex app-server --listen ws://`（远端 `wss://` + 令牌鉴权）的双向 JSON-RPC 2.0 协议实现 `REMOTE_SESSION` Adapter，支持多会话多目录（`thread/start`）、流式回合（`turn/start`）、运行中引导（`turn/steer`）、中断（`turn/interrupt`）、会话分支（`thread/fork`）与工具审批。
2. **阶段 2：并发协同适配（`codex-rs` 薄拦截层）** — 鉴于 Codex 原生插件（`Skills + MCP + 外部 Hooks`）暂未完整覆盖只读/搜索工具拦截、失败回滚钩子（`PostToolUseFailure`）与按目录替换 Shell 沙箱，计划在 `codex-rs/core` 工具统一分发入口维护极简薄拦截层（转发 `/joint/{begin,end,abort,exec}`、路由 `joint-bash` 并在 `app-server` 暴露目录激活探针），3-way rebase 与写集隔离逻辑全部留在 `workspace-agent`，按上游 `rust-v*` 稳定 tag 定期同步；若上游后续原生补齐上述能力，则优先回归官方原版。

普通工作树和 XFS 可分别运行下列控制面集成测试。测试会为每个用例启动临时 Rust 节点，Linux 的 XFS 测试还需指定 `TEST_XFS_ROOT`。

```powershell
cargo build --locked -p workspace-agent
python -m pytest tests/task/test_workspace_agent.py tests/agents/test_domain_tool_channels.py -n 0
```

## 数据库迁移

```powershell
python -m alembic current
python -m alembic heads
python -m alembic upgrade head
```

新增迁移和检查要求见 [Alembic 说明](alembic/README.md)。应用升级前先完成迁移，不通过重建数据库处理版本差异。

业务并发测试通过 `TEST_POSTGRES_URL` 连接 PostgreSQL。设置该变量后，相关测试在连接指定的数据库内自动创建并清理独立 schema，账号需要该库的 `CREATE` 权限。Git 资源准备测试另用 `PROVISION_LIVE_TEST=1` 启用真实 PostgreSQL 和 Redis。[诊断流程验证说明](app/domains/diagnosis_playbook/README.md#验证)

## 开发检查

```powershell
python -m pip install -r requirements-dev.txt
python -m ruff check .
python -m ruff format --check .
python check_file_lines.py
cargo build --locked -p workspace-agent
python -m pytest tests
```

后端测试限定 `tests` 目录，避免收集 `tmp/` 中外部项目的测试。真实 OpenCode 验收会访问真实模型与服务，应按[专用说明](tests/live_opencode/README.md)显式运行。

默认使用 pytest-xdist 自动并行执行，最多启动 8 个进程；可通过 `python -m pytest tests -n 4` 指定进程数。快照目录逐例隔离。

串行执行及统计慢用例使用 `python -m pytest tests -n 0 --durations=25`。并行调度只用于提高吞吐，不能作为单用例优化或串行耗时对照的依据。

### 生成跨端协议

安装后端依赖和前端 npm 依赖后，改动 Python 协议模型或 DSH 诊断工具定义时，从仓库根目录运行以下命令。Python 脚本导出 Web 和桌面运行时共用的 JSON Schema，并生成 DSH 工具清单。Node 脚本再从 JSON Schema 生成 TypeScript 类型和校验器使用的 Schema 索引。提交时一并更新生成文件。

```powershell
python services/control/scripts/export_protocols.py
npm run contracts
```

### 代码规范

统一配置为 [`ruff.toml`](ruff.toml)，Ruff 版本由 [`requirements-dev.txt`](requirements-dev.txt) 固定；升级时同步调整 `required-version`。目标 Python 3.10，120 列、4 空格缩进、双引号。仓库根目录运行 `python -m ruff check services/control` 也会读取同一配置。

规则检查未定义名称、未使用导入、导入排序、可变默认值、闭包捕获、异常链和后台任务引用等。生产函数的圈复杂度与分支数上限均为 15，语句数上限为 60；超限时按职责重构。测试和 Alembic 迁移仅豁免这三项结构指标。

允许有意义的返回中间变量、显式异常忽略、普通 if/else 和嵌套资源上下文；不强制所有函数添加文档字符串或类型注解，不对长 URL、字符串和中文注释强制截断。FastAPI 的依赖声明使用精确白名单。

默认检查不改源码，不启用不安全自动修复。`F401` 仍报告但不自动删除导入，避免破坏 ORM 注册或插件加载；公开导出使用 `__all__` 或显式重导出。局部例外用带规则编号和原因的 `# noqa: CODE`，不用整文件统一忽略。

日常先检查具体文件、查看修复差异，再运行相关测试；提交前执行上面的全量检查。GitHub Actions 的 `Source quality` 工作流检查 Ruff、格式和文件行数。

### 单文件行数

Python、Vue、TypeScript、JavaScript、样式与 HTML 源文件最多 1500 行，含空行和注释；Vue 的 template / script / style 合并计算。检查覆盖 Git 已跟踪与未忽略的新文件，存量超限文件也会失败。

前端 build / test 脚本先执行门禁，后端完整 pytest 包含门禁测试。具体前端命令见[前端指南](../../apps/web/README.md#适配边界和检查)。

## 后台作业与队列中心

`ai_jobs` 保存执行状态、进度、版本、取消意图和结果提交记录。技能分析表保留分析报告；API Mock 表保留业务关联；准备作业表保留创建请求与资源关联。它们的执行字段是统一作业的只读投影，不再保存另一份执行结论。

领域执行通过 `jobs/domain_jobs.py` 提交与上报，复用现有认领、租约、心跳、进程监督和回收器。产物和 `completion_json` 在同一事务中提交；执行资源确认结束后，由 convergence 推进终态。恢复读取已经提交的完成证据，避免重做业务副作用。初始化继续使用既有的逐步恢复日志，并关联独立作业；基线资源的有效性与每次构建历史分别保存。

队列查询在数据库中完成授权、筛选、计数和分页。排序为业务更新时间、创建时间、ID 的降序；心跳不改变业务更新时间。每一页读取当前数据库快照，动态变化时刷新列表；静态数据有确定顺序。列表、详情和操作使用同一权限及能力规则。`version` 用于拒绝重复或迟到的快照，进度百分比不参与新旧判断。

`job_attempts` 保存实际认领的尝试；`job_events` 保存已提交版本并承担通知重投。通知失败不阻止调度。用户重新执行会创建带 `retry_of_job_id` 的新作业，同一原作业的重复重新执行命令返回同一个后继；原终态与结果保留。自动故障恢复保留原身份并新增尝试。重新执行默认重放已保存的业务输入，执行身份采用当前操作者；WORKTREE 分析读取当前工作副本，基线重新准备当前规格版本，两者在新作业中记录输入政策与版本依据。

### 后续执行后端

`jobs/backends.py` 描述执行能力与当前 durable 后端。执行归属、外部任务 ID、计划 ID、应执行时间和幂等命令身份均由平台持久化；认领与回收仅处理所属后端。定时触发身份基于计划及带时区的应执行时点。

Celery 与计划调度尚未实现，也未安装相应依赖。接入时需要实现可靠投递、外部身份绑定、受保护的状态与结果上报、控制确认和故障对账，并明确唯一重试责任方。计划还需约定补跑及重叠策略；暂停计划不取消已接受的执行。派发成功、撤销请求和外部技术状态不能直接替代平台作业结果。

## 常见问题

| 现象 | 优先检查 |
| --- | --- |
| API 启动或就绪检查失败 | 虚拟环境、依赖、`DB_*` 配置、迁移版本，以及 Redis 是否可访问 |
| Agent 无法执行 | 确认 OpenCode 为 `v2.x.x` 最新版（勿用 `v1.x`）、远端 URL、HTTP Basic 认证与模型是否正确；若使用历史兼容的 Claude CLI 则核对运行账号权限 |
| 前端请求失败或 404 | API 是否为当前代码启动；Web 开发代理 `VITE_DEV_API_TARGET`，桌面端的服务器地址配置 |
| 跨域请求被拒绝 | `CORS_ORIGINS` 是否包含实际前端来源 |
| 新的环境配置没有生效 | 是否重启服务；Docker 是否重新创建容器；系统配置是否已有覆盖值 |
| 搜索没有结果 | 搜索是否开启、回填状态、Redis；使用 ES 时再检查索引和向量配置 |
| 联合开发报插件不可用或节点未配置 | 检查 OpenCode `plugins` 配置与 `WORKSPACE_JOINT_URL` / `WORKSPACE_JOINT_CREDENTIAL`、`bash` 执行权限，以及节点 `xfs_reflink` + `WORKSPACE_JOINT_TOKEN` 配置 |

默认日志在 `services/control/logs/app/application.log`，Agent 会话日志在 `services/control/logs/ai_sessions/`；可通过 `LOG_DIR` / `AI_SESSION_LOG_DIR` 调整。
