# 后端镜像
# build context 必须是仓库根目录：
#   docker build -f deploy/docker/control.Dockerfile -t workspace-api .
FROM python:3.12-slim

ENV PYTHONUNBUFFERED=1 \
    PYTHONDONTWRITEBYTECODE=1 \
    PIP_NO_CACHE_DIR=1 \
    PIP_INDEX_URL=https://mirrors.cloud.tencent.com/pypi/simple \
    PIP_TRUSTED_HOST=mirrors.cloud.tencent.com \
    APP_HOME=/app

# 腾讯云镜像加速
RUN sed -i 's|deb.debian.org|mirrors.cloud.tencent.com|g' /etc/apt/sources.list.d/debian.sources 2>/dev/null || \
    sed -i 's|deb.debian.org|mirrors.cloud.tencent.com|g' /etc/apt/sources.list 2>/dev/null || true

# 运行时依赖：
#  - git / openssh-client : 控制面 Skill 导入等 Git 操作，可挂载独立 SSH 凭据
#  - nodejs / npm         : 控制面 MockJS 运行依赖
#  - curl/ps              : 诊断与进程树回收（process_supervisor 用 psutil）
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        git openssh-client ca-certificates curl procps nodejs npm \
    && rm -rf /var/lib/apt/lists/*

# Claude Code CLI（已废弃，默认不再安装；新部署请使用外部 OpenCode v2.x 服务）
# 仅兼容存量环境时可传 --build-arg INSTALL_CLAUDE_CLI=true
ARG INSTALL_CLAUDE_CLI=false
RUN npm config set registry https://registry.npmmirror.com && \
    if [ "$INSTALL_CLAUDE_CLI" = "true" ]; then \
        npm install -g @anthropic-ai/claude-code \
        && npm cache clean --force ; \
    else echo "skip claude cli" ; fi

WORKDIR ${APP_HOME}

COPY services/control/requirements.txt /tmp/requirements.txt
RUN pip install --no-cache-dir -r /tmp/requirements.txt

# Mock 网关随机响应的运行时依赖，不依赖前端构建产物。
COPY services/control/package.json services/control/package-lock.json ${APP_HOME}/
RUN npm ci --omit=dev && npm cache clean --force

COPY services/control/alembic.ini ${APP_HOME}/alembic.ini
COPY services/control/alembic ${APP_HOME}/alembic
COPY services/control/app ${APP_HOME}/app

# 运行态目录（由 compose 挂卷持久化，见 docker-compose.yml）
RUN mkdir -p ${APP_HOME}/storage/skills \
             ${APP_HOME}/tmp/api_mock_workspace \
             ${APP_HOME}/tmp/cli_state \
             ${APP_HOME}/tmp/workspace_archive \
             ${APP_HOME}/logs/ai_sessions

EXPOSE 8000

# 单 worker 是硬性约束：进程内运行态 + Agent 会话状态不可跨副本共享
# （README「当前边界」）。不要改成 --workers > 1，也不要靠 compose 扩副本。
CMD ["uvicorn", "app.main:app", "--host", "0.0.0.0", "--port", "8000", "--workers", "1"]
