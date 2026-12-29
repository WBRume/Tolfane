# Docker 部署

[项目首页](../../README.md) · [全部文档](../../README.md#文档导航) · [后端配置](../../services/control/README.md) · [搜索部署](../search/README.md)

本目录的 Compose 启动 PostgreSQL 18（pg_jieba、pgvector）、Redis、独立 Rust 执行节点、单进程 API 和 Nginx Web，并在 API 启动前执行数据库迁移。它不包含桌面客户端，适合内部试用部署。

`postgres` 服务使用随仓库提供的 Dockerfile 构建镜像，`migrate` 服务在业务库启用 `pg_jieba` 和 `vector`。[PostgreSQL Dockerfile](postgres-18-jieba-vector/Dockerfile)

## 首次启动

安装并启动 Docker Engine / Docker Desktop 与 Compose 插件。从仓库根目录执行：

```powershell
cd deploy/docker
Copy-Item .env.example .env
```

编辑 [配置模板](.env.example) 对应的 `.env`：

- 替换 `JWT_SECRET_KEY` 和 `DB_PASSWORD`。Compose 使用 `DB_USER`、`DB_PASSWORD` 和 `DB_NAME` 初始化 PostgreSQL。
- 为 `WORKSPACE_AGENT_TOKEN` 填写至少 32 字节的独立随机凭证。使用私有 Git 时配置 `WORKSPACE_GIT_HOSTS` 和节点账号的 SSH 凭据。
- 按需配置 Redis 密码。
- 本机默认 `WEB_PORT=8080`。同一宿主机运行多套部署时，为每套部署设置不同的 `COMPOSE_PROJECT_NAME` 和 `WEB_PORT`，并使用独立的 `volumes/` 目录。远程部署时，把 `FRONTEND_BASE_URL` 和 `CORS_ORIGINS` 改为实际访问地址。
- 默认 `AGENT_BACKEND=opencode`，需准备外部可访问的 **OpenCode v2.x（最新 `v2.x.x` 版本，不兼容 `v1.x`）** 服务，并修改 `OPENCODE_SERVER_URL` 与认证凭据；详见[Agent 配置](../../services/control/README.md#配置-agent)。远端地址必须能从 API 容器访问；访问宿主机服务时使用部署环境可达的宿主机地址。

```powershell
docker compose up -d --build
docker compose ps -a
docker compose logs --tail=100 migrate api
```

确认 `migrate` 以退出码 0 完成，`api` 为 healthy，再打开 [本地 Web 页面](http://localhost:8080)。首个注册账号是管理员，可进入系统配置检查 Agent、搜索等能力。

## Agent 连接

- **OpenCode v2.x（默认 / 推荐）**：当前全部新特性均基于 **OpenCode v2.x（请安装最新 `v2.x.x` 版本，勿使用 `v1.x`）** 构建。OpenCode 服务在容器外独立部署或宿主机运行，在 `.env` 或系统配置填写容器可达的 `OPENCODE_SERVER_URL`、`OPENCODE_SERVER_USERNAME`、`OPENCODE_SERVER_PASSWORD`。容器内的 `127.0.0.1` 指向容器自身，连接宿主机服务需填写宿主机内网地址。
- **DSH（待适配）**：基础会话可用，领域工具与近期新特性计划后期适配；服务同样在容器外单独准备，并在系统配置或 `.env` 中填写 `DSH_SERVER_URL` 与认证信息。
- **Claude Code CLI（已废弃）**：仅保留历史兼容，不再作为默认引擎。后端镜像默认**不再预装** Claude Code CLI（`INSTALL_CLAUDE_CLI=false`），Compose 中也默认关闭了 `/root/.claude` 挂载。若存量部署仍需兼容，构建时传入 `--build-arg INSTALL_CLAUDE_CLI=true`，在 [Compose 文件](docker-compose.yml) 中取消 `./volumes/claude:/root/.claude` 注释，并按其授权方式配置 API Key 或执行 `docker compose exec api claude` 完成登录。

工作区克隆私有仓库需要为执行节点提供 Git 凭据。控制面单独执行的 Skill 导入使用 API 容器凭据，SSH 挂载示例见 [Compose 文件](docker-compose.yml)。

## Git SSH 主机密钥

使用 SSH 仓库前，从 Git 服务的可信渠道核对主机指纹，并将对应的公钥登记到实际执行 Git 的账号的 `known_hosts`。仓库可访问性校验、分支和标签查询以及工作区克隆、更新都会使用该账号的 SSH 配置。

- 默认节点账号为 `worker`，UID 10001，SSH 目录为 `/home/worker/.ssh`。由宿主机管理该目录及权限，私钥只允许该账号读取。
- Compose 的 API 容器使用 `/root/.ssh/known_hosts`。启用上述 SSH 目录挂载时，将可信记录放到宿主机的 `volumes/ssh/known_hosts`。
- 远程工作区执行节点和桌面同机资源服务分别使用运行账号的 SSH 配置。它们连接同一 Git 服务器时，应在各自的执行环境登记公钥。

## 配置与数据

- `.env` 保存部署环境配置；修改后用 `docker compose up -d --force-recreate api` 重新创建 API 容器，单纯 `restart` 不会更新环境变量。
- `volumes/` 保存 PostgreSQL、Redis、Skills、上传文件、任务与 CLI 状态、日志和已挂载的凭据。升级前备份数据库、运行数据及配置密钥。
- 结项证据附件默认保存在宿主机的 `volumes/storage/task-evidence-attachments`。如需指定项目之外的持久化目录，在 `.env` 设置 `TASK_EVIDENCE_ATTACHMENT_HOST_DIR`。`TASK_EVIDENCE_ATTACHMENT_ROOT` 是 API 容器内的绝对路径。切换宿主机目录时，先停止 API 并复制原目录内容，再重新创建 API 容器。
- API 保持一个进程、一个副本；不要增加 `--workers` 或扩展 `api` 副本。
- PostgreSQL 默认提供全文和向量检索。向量服务凭据、Elasticsearch 和独立 worker 见[搜索部署](../search/README.md)。
- Web 语音模式通过构建参数 `SPEECH_BUILD_MODE` 选择，运行服务的在线语音供应商另行配置，见[语音说明](../../apps/web/README.md#语音输入构建时选择-api--离线--关闭)。

## 更新与排错

更新代码后重新执行 `docker compose up -d --build`，确认本次迁移成功后再使用。检查服务时可执行：

```powershell
docker compose ps -a
docker compose logs --tail=100 postgres redis migrate workspace-agent api web
docker compose exec api python -c "import urllib.request; print(urllib.request.urlopen('http://127.0.0.1:8000/health/ready').read().decode())"
```

数据库连接失败先核对数据库名与密码；Agent 失败先核对容器内的授权及远端网络连接。更多检查见[后端常见问题](../../services/control/README.md#常见问题)。


## 托管节点

复制 `.env.example` 后为 `WORKSPACE_AGENT_TOKEN` 生成独立随机值，至少 32 字节。默认 `COMPOSE_PROFILES=node` 启用独立 worktree 节点，数据保存在命名卷 `workspace`。管理端口只对容器网络开放。由节点向 OpenCode 签发临时回调凭证，`WORKSPACE_AGENT_TOOL_URL` 必须是 OpenCode 可达地址，且两者能访问相同绝对路径。将内部 Git 域名加入 `WORKSPACE_GIT_HOSTS`。

启用独立搜索 worker 时在 `.env` 设置 `COMPOSE_PROFILES=node,search`，或显式执行 `docker compose --profile node --profile search up -d --build`。仅指定 `--profile search` 会覆盖默认的节点配置。

使用外部 XFS 节点时取消 `node` profile，按[执行节点部署](../../services/workspace-agent/README.md)在主机配置工作树与管理凭证。将控制面配置改为对应私网地址、策略、节点标识与管理凭证。Agent 的模型、MCP、RAG 和网络策略由 Agent 服务自己的部署配置管理。
