# workspace-agent 执行节点

执行节点负责托管工作区的磁盘、Git 和并行开发操作。控制面保存业务状态，调用节点执行任务。同机部署也通过 HTTP 调用独立进程。节点运行需要 Git，使用 SSH 仓库时还需 OpenSSH 客户端。Rust 二进制内含 SQLite、Zstd 和各语言的 Tree-sitter 文法。

| 使用场景 | 存储策略 | 所需环境 |
| --- | --- | --- |
| 常规托管任务、独立 Git 工作树 | `worktree` | Windows、macOS 或 Linux |
| 大仓库快速创建任务、共享只读模板 | `xfs_reflink` | Linux，启用 reflink 的 XFS，支持纳秒时间比较的 Git，用户命名空间、OverlayFS 和下述挂载服务 |
| 多个 OpenCode 任务轮内对齐与独立交付 | `xfs_reflink` 和独立工具凭证 | 另需本机 OpenCode 插件、用户命名空间、OverlayFS、委派的 cgroup v2 |

## 构建和检查

在仓库根目录运行。安装 Rust stable、平台 C/C++ 编译器和 Git。`build.rs` 根据[命令契约](../../contracts/node/operations.json)生成严格的命令类型，公共路径与完整性校验位于 [workspace-core](../../crates/workspace-core)。

```sh
cargo build --locked --profile node -p workspace-agent -p joint-bash
cargo fmt --all -- --check
cargo clippy --locked -p workspace-agent -p joint-bash --all-targets -- -D warnings
cargo test --locked -p workspace-agent -p joint-bash -- --test-threads=1
```

默认产物在 `target/node/`。Linux 可使用安装好 `musl-gcc` 的本机构建静态版本。

```sh
target="$(uname -m)-unknown-linux-musl"
rustup target add "$target"
CC=musl-gcc cargo build --locked --profile node --target "$target" -p workspace-agent -p joint-bash
file "target/$target/node/workspace-agent" "target/$target/node/joint-bash"
```

普通托管节点也可从仓库根目录通过 `docker build -f deploy/docker/workspace-agent.Dockerfile -t workspace-agent .` 构建。默认 Compose 使用独立容器和数据卷。需要联合 Shell 的机器按下文设置 Linux 系统服务和委派。

## 配置与启动

复制 [节点环境模板](.env.example)，由进程管理器注入变量。二进制直接读进程环境。节点与控制面分别存放配置，管理凭证使用至少 32 字节随机值，可用 `openssl rand -hex 32` 生成。

| 设置 | 作用 |
| --- | --- |
| `WORKSPACE_DATA_ROOT` | 专属绝对路径。服务账户需读写，目录各层禁止符号链接或重解析点。一个根目录只允许一个节点进程持有 |
| `WORKSPACE_NODE_ID` | 仅限英文字母、数字、下划线和连字符。控制面的 ID 与节点保持一致 |
| `WORKSPACE_AGENT_BIND` | 监听 IP 与端口，默认 `127.0.0.1:8098`。远程部署填具体内网 IP |
| `WORKSPACE_AGENT_TOOL_URL` | 领域工具临时回调地址的前缀，须能从调用工具的运行环境访问 |
| `WORKSPACE_AGENT_TOKEN` | 控制面与节点共用的管理凭证，单独保存在受限文件或密钥管理系统 |
| `WORKSPACE_STORAGE_STRATEGY` | 节点和控制面选择同一策略。数据根首次启动时登记节点 ID、绝对路径与策略 |
| `WORKSPACE_GIT_HOSTS` | 精确主机白名单，以逗号分隔。例如 `gitee.com,git.internal:8443`。仅写主机名允许该主机的其他端口 |
| `WORKSPACE_PARALLELISM` | 同时运行的作业上限，默认 6，范围 1 到 64 |
| `WORKSPACE_TEMPLATE_LIMIT` | 空闲 XFS 模板的回收目标，默认 6，范围 1 到 32。使用中的基线始终保留 |
| `WORKSPACE_VIEW_SOCKET` | XFS 模式的本机 Unix 套接字，节点和挂载服务取同一路径 |

### XFS 与开发目录

普通 Git 节点可直接启动。XFS 节点需和同机 OpenCode 共享私有挂载命名空间。部署样例沿用测试机的服务名，见 [挂载单元](deploy/traceforge-views.service) 和 [启动器](deploy/join-views)。按实际部署统一替换专用账户、数据根、单元名和绝对路径。启动器和二进制由 root 安装，权限为 `0755`，账户不能改写。两个网络服务和挂载服务使用同一非 root 账户。原有只读配置挂载也要在挂载单元声明。

在节点和 OpenCode 的 systemd 单元分别增加如下配置，将原来的绝对启动命令作为启动器参数。下方以节点为例，OpenCode 保留原来的监听地址、参数和环境。须同时保留节点的 cgroup 委派。

```ini
[Unit]
After=traceforge-views.service
BindsTo=traceforge-views.service
PartOf=traceforge-views.service
[Service]
Environment=WORKSPACE_VIEW_SOCKET=/run/traceforge-views/control
ExecStart=
ExecStart=+/usr/local/libexec/join-views /usr/local/libexec/workspace-agent
```

执行 `systemctl daemon-reload` 后启动两个服务。检查三个 MainPID 的 `/proc/<pid>/ns/mnt` 一致。启动器只为加入挂载命名空间临时使用主机权限，在执行网络服务前降权。两个网络进程应为非 root，`CapEff` 为零且 `NoNewPrivs` 为 1。挂载进程只有新用户命名空间内的权限，只接受同账户套接字请求。宿主机直接查看任务路径时看不到合成目录，应从同一挂载命名空间只读检查。

- `templates/<repo>/<sha>/tree` 保存 Git 检出。每个任务的 Git 管理信息、写入层和索引独立，承载初始快照、独立交付和撤销。
- `node/layers/<digest>/tree` 只包含允许进入开发目录的文件，链接按文本处理。OpenCode 只打开 `joint-work/<task>`。各任务按需写入独立上层，工具完成后根据归属生成交付差量。沙箱继续隔离网络、进程及文件系统。
- 首次运行先提交冻结输入，再在数据库事务外调用 `task.joint/prime` 构建不可变目录。此时不会打开作者目录、获得工具写权限或绑定会话。真正启动前必须重新核对执行身份、仓库、快照及工作树内容。桌面端遇到同一任务的写锁会收到 `TASK_BUSY`，使用原操作编号重试。
- 挂载记录先落盘。重启时先验证基线并恢复挂载，再处理任务。暂停、释放和重试必须先卸载再清理写入层。切换版本前须排空旧节点、清理旧模板和一次性开发视图，既有任务数据应离线转换，禁止直接套用旧节点目录。

开发时可使用仅本机可读的配置文件。以下命令在仓库根目录运行，文件中的值须符合 shell 语法且来源可信。

```sh
set -a
. ./services/workspace-agent/.env
set +a
./target/node/workspace-agent
```

在控制面的 [环境模板](../control/.env.example) 中配置 `WORKSPACE_AGENT_URL`、`WORKSPACE_AGENT_TOKEN`、`WORKSPACE_NODE_ID` 和 `WORKSPACE_STORAGE_STRATEGY`。管理 URL 是控制面能访问的节点地址，例如 `http://10.0.0.8:8098`。节点自带 HTTP 监听，远程链路应使用受限私网或带 TLS 的代理。仅对控制面和获准使用工具的网络开放所需路由。

### Linux 系统服务

先创建专用低权限 Linux 账户 `workspace-agent`，为其准备可读写的数据目录。二进制和插件文件由管理员安装并保持只读。管理员将节点环境写入 `/etc/workspace-agent/agent.env`，属主 root，权限 `0600`。下面的单元适用于数据根 `/var/lib/workspace-agent`。使用其他 XFS 挂载点时同步修改 `RequiresMountsFor`。

```ini
[Unit]
Description=Tolfane workspace execution node
After=network-online.target
Wants=network-online.target
RequiresMountsFor=/var/lib/workspace-agent

[Service]
Type=simple
User=workspace-agent
Group=workspace-agent
EnvironmentFile=/etc/workspace-agent/agent.env
ExecStart=/usr/local/bin/workspace-agent
Restart=on-failure
TimeoutStopSec=90
KillMode=mixed
UMask=0077
Delegate=cpu memory pids
DelegateSubgroup=host

[Install]
WantedBy=multi-user.target
```

保存为 `/etc/systemd/system/workspace-agent.service`。普通托管模式可省略两条 `Delegate` 相关指令。联合模式需要 systemd 识别这两条指令，且专用子组名为 `host`。先核对单元再启动。

```sh
systemd-analyze verify /etc/systemd/system/workspace-agent.service
systemctl daemon-reload
systemctl enable --now workspace-agent.service
systemctl status workspace-agent.service
journalctl -u workspace-agent.service -n 80 --no-pager
pid=$(systemctl show workspace-agent.service -p MainPID --value)
cat "/proc/$pid/cgroup"
```

联合模式的进程应位于 `0::/.../workspace-agent.service/host`。父组需要允许委派 `cpu`、`memory`、`pids` 和 `cgroup.kill`。服务以非 root UID/GID 运行。不要给服务添加全局挂载权限，也不要通过特权容器绕过隔离检查。

## OpenCode 联合开发

1. 将数据根放在独立 XFS 路径，如 `/data/workspace-agent`，避免 `/tmp`、`/usr`、空格、逗号和冒号。运行 `findmnt -T /data/workspace-agent` 和 `xfs_info /data/workspace-agent` 核实卷和 `reflink=1`。启动时节点逐项验证挂载 ID、文件系统类型、`FICLONE` 与 Git 的 `USE_NSEC` 行为。失败会阻止启动。
2. 节点设置 `WORKSPACE_STORAGE_STRATEGY=xfs_reflink` 和独立的 `WORKSPACE_JOINT_TOKEN`。令牌至少 32 字节，与管理凭证不同。绑定具体内网 IP 时，节点在同一端口额外监听 `127.0.0.1` 的 `/joint/*`，私网监听器只处理管理和工具中继接口。禁止通配监听。仅同机部署可直接绑定 `127.0.0.1`。
3. 将 [插件目录](../../integrations/workspace-joint) 中的 `package.json`、`index.js` 和本机架构的静态 `joint-bash` 放在同一只读目录。包装器需可执行。OpenCode 进程必须能访问节点使用的相同绝对路径，并能读写联合视图。为 OpenCode 单独注入工具凭证文件的路径，令牌文件仅允许该进程账户读取。
4. 将插件目录加入 OpenCode 配置的 `plugin` 数组，重启 OpenCode 和节点。在联合任务实际目录调用 OpenCode 的 `GET /api/plugin?location[directory]=...`，确认 `workspace-joint` 状态为 `active`。控制面也会在使用联合视图前检查该状态。

```sh
target="$(uname -m)-unknown-linux-musl"
install -d -m 0755 /opt/opencode-plugins/workspace-joint
install -m 0644 integrations/workspace-joint/index.js integrations/workspace-joint/package.json /opt/opencode-plugins/workspace-joint/
install -m 0755 "target/$target/node/joint-bash" /opt/opencode-plugins/workspace-joint/joint-bash
```

OpenCode 配置示例

```json
{
  "plugin": ["file:///opt/opencode-plugins/workspace-joint"]
}
```

以下两个变量只给 OpenCode，凭证文件存放节点 `WORKSPACE_JOINT_TOKEN` 的原值。

```dotenv
WORKSPACE_JOINT_SOCKET=127.0.0.1:8098
WORKSPACE_JOINT_CREDENTIAL=/etc/opencode/joint-token
```

插件只接管 `joint-work/<任务>`。读写工具在调用前获取当前联合内容，结束时由节点核对实际修改、记录归属并更新独立版本。Shell 通过 `joint-bash` 提交请求，由节点在用户、挂载、网络、PID、IPC、UTS 命名空间和 OverlayFS 内执行。子进程在命名空间内使用 UID/GID 65534，清空宿主环境并丢弃能力。命令默认限 35 秒、1 个 CPU 核、256 MiB 内存、24 个进程，单文件 8 MiB、单次写入 32 MiB。需要额外工具时设置 `WORKSPACE_JOINT_TOOLCHAIN`，其祖先目录以及工具树内所有目录和文件均须归 root 所有，组和其他用户均不可写。树内只接受目录和无额外硬链接、无 setuid / setgid 的常规文件。工具链只读挂载到 `/tools`。工具执行失败时检查 cgroup 委派、用户命名空间与 OverlayFS 支持，不要直接在宿主环境重放命令。

### 联合目录的 Git 检查

仓库任务首次运行 Shell 时，节点按任务固定的提交和联合视图允许读取的路径生成只读 Git 基线。任务根目录只有一个合成的 HEAD，仓库目录保留在相对路径里。可以在仓库内运行 `git diff -- 路径`，也可以在任务根运行 `git -C 仓库目录 diff -- 路径`。差异包含当前联合视图相对固定基线的变化。提交前请在本地任务目录核对独立交付。这里的 HEAD 不是上游提交，不能用来推送或查询真实分支历史。

只读挂载仅在沙箱内可见，没有宿主仓库的远端地址、凭证配置、钩子或 Git 对象库引用。沙箱父进程单独核验启动和退出，普通非零退出码由命令返回。初始化失败、异常终止、写入范围不符或命令失败产生的写集均不能发布。排查时先核对工具记录中的工作目录、命令和退出码。

### 大仓库首次准备

XFS 模板中不超过 8 KiB 的普通文件复制到独立 inode，更大的文件使用 reflink。初次建立私有对象目录时，节点在任务锁内分批读文件，检查文件身份和内容后写入隔离的待发布目录。所有工作线程完成且数据落盘后，通过不覆盖已有目录的原子重命名发布，再次落盘后才登记快照。如果发布中断，下次扫描会回收尚未发布的待处理目录。已有对象目录继续按变更对象增量写入。不要在运行中的任务上手工删除快照或对象目录。

## 运行检查与故障处理

在已安全载入管理令牌的终端检查节点。健康接口返回节点 ID、策略、数据根、路径格式与磁盘容量。不要在终端回显令牌或将它写入诊断日志。

```sh
printf 'Authorization: Bearer %s\n' "$WORKSPACE_AGENT_TOKEN" |
  curl --fail --silent --show-error --header @- "$WORKSPACE_AGENT_URL/health"
```

- `POST /operations` 的请求由 `id`、`node`、`command` 组成。`id` 使用 UUID，`command` 由 `op` 和 `params` 组成。添加 `Prefer: respond-async` 可立即获得回执。相同 ID 和相同参数可重取结果，重复 ID 携带不同参数会被拒绝。
- `GET /operations/{id}` 查询状态，`GET /operations/{id}/events` 返回逐行 JSON 进度，`DELETE /operations/{id}` 请求取消。节点在 Git 命令及任务阶段间检查取消。重启后中断的操作会标记为 `WORKSPACE_OPERATION_UNCONFIRMED`，应核对任务状态和已有资源再决定后续操作。
- `/files/{task}/...` 使用流式对象、资产或副本传输。领域中继使用 `/relays/{id}` 和短期 `/tools/{id}` 凭证。管理、插件和领域回调凭证不能混用。
- Git 支持白名单内的 HTTPS、HTTP、SSH、Git 协议及本机 `imports/` 内仓库。优先使用 SSH 或 HTTPS。SSH 主机指纹需提前通过可信渠道核对并配置到服务账号的 `known_hosts`。使用 SSH 密钥或凭证助手，禁止在仓库地址嵌入密码、HTTP 用户信息或查询令牌。自动重定向、Git 地址重写、越界链接、LFS 和 Git 子模块会被拒绝。
- 节点将操作回执、任务状态、工作区绑定和仓库代际路由写入 `node/store.sqlite3`，采用 WAL。备份时先停止接入并优雅停止服务，整体保存同一数据根，包括 SQLite 文件、Git 对象、工作树和快照。恢复时保留原绝对路径、策略和节点 ID。切勿在运行中手工删除仓库、索引、锁文件或 WAL。
- `repos/` 保存共享裸库，`templates/` 保存 XFS 模板，`tasks/` 是各任务独立工作树，`joint-work/` 是联合视图。休眠将 HEAD、暂存树和原始工作区内容分开保存，任务根额外文件压缩到 `cold/`。`snapshots/` 保存撤回与更新候选，`objects/` 和 `assets/` 保存内容对象与原件。
- 控制面通过 `node.collect` 定期提交绑定仓库、固定提交和资产引用。节点只接受更高版本的引用。引用超过 2 小时未刷新时推迟仓库整理和失效资产清理。轻维护合并小包，重整理校验独立新库后切换路由。活跃工作树继续使用旧库，休眠任务与撤回引用迁移后再次核对，旧库无引用才可回收。
- `node.stats` 的目录占用通过有时限的后台扫描刷新，首次响应可为 `scanning`。XFS 共享模板和工作树只统计数量，实际剩余容量看 `capacity.free_bytes`。检查 `gc.deferred_reason`、`repositories` 与 `hibernate_retries` 定位让路、旧库保留或休眠失败。`node.purge_expired` 仅清理过期回收站和可释放预览。保留时间、CPU 和 I/O 阈值见环境模板。

## 独立 XFS 验收

选择可写的 XFS 试验目录，避开线上数据根。运行测试的进程和专用挂载服务必须处于同一个私有挂载命名空间。普通单测不设置 `TEST_XFS_ROOT` 时会跳过真实 XFS 工作树。专用挂载服务的工作目录为试验根，使用空目录和同一非特权账户，向挂载服务和测试命令同时传入下列两个环境变量。仅在隔离的测试环境中设置 `TEST_XFS_ROOT`，它允许挂载服务处理该根目录内以 `.tmp` 开头的临时节点。

```sh
target="$(uname -m)-unknown-linux-musl"
export TEST_XFS_ROOT=/data/agent-validation
export WORKSPACE_VIEW_SOCKET="$TEST_XFS_ROOT/control"
mkdir -p "$TEST_XFS_ROOT"
# 在试验根启动 workspace-agent views 后，按上面的启动器示例加入该服务的挂载命名空间再执行。
cargo test --locked -p workspace-agent --lib storage:: -- --test-threads=1
python3 services/control/benchmarks/workspace_reflink.py \
  --root "$TEST_XFS_ROOT" --agent "$PWD/target/$target/node/workspace-agent" \
  --size-mib 64 --tasks 8 --workers 2
```

[基准脚本](../control/benchmarks/workspace_reflink.py) 需要 Python 3.10+、Git 和 `df`。脚本使用临时数据根、随机管理令牌和临时回环端口，真实调用 Rust 节点注册并物化任务，检查分支内容、工作树状态、在用模板固定、OverlayFS 挂载以及私有写入隔离。退出时先释放已登记的任务再停止进程并清理目录。去掉三个规模参数后使用 2560 MiB 仓库、52 个任务、2 个并发工作线程。报告包含启动耗时、整体耗时、单次检出和状态检查峰值以及文件系统实际增量。该基准只测存储，联合开发另需通过真实 OpenCode 会话核对工具调用、审批后续写和独立交付。

## 升级与巡检

- 用 `systemctl show <服务名> -p DropInPaths -p EnvironmentFiles` 同时核对节点与 OpenCode 的配置来源。临时 drop-in 和只读绑定可能使进程继续读取其他插件目录或凭证。检查实际插件的激活状态、来源和路径，再用真实工具读写测试仓库。排障时不要把环境变量值或整个进程环境写入日志。
- 启动新节点前停止分配新任务，等到所有运行、准备和收尾操作结束，再停止旧进程。除了 AI 作业还要检查协同状态和节点操作，避免最后一份快照仍在写入。新数据根先备份，切换前核对 workspace、task、Git 基线和快照保留计划。
- 节点在 `node/store.sqlite3` 存放 WAL 状态和操作回执。超过 32 KiB 的回执按摘要共享 Zstd 压缩对象，最后一条引用过期后才回收。默认保留 168 小时，参数为 `WORKSPACE_AGENT_RECEIPT_TTL_HOURS`。不要在运行中单独拷贝数据库主文件。
- 生产身份与沙箱的检查应在部署机执行。下面两个命令需沿用上文的测试挂载环境及启动器，以独立服务账号执行。

```sh
python3 tools/acceptance/startup.py --root "$TEST_XFS_ROOT" --agent "$WORKSPACE_AGENT_BINARY" --runs 5
python3 services/control/benchmarks/workspace_reflink.py --root "$TEST_XFS_ROOT" --agent "$WORKSPACE_AGENT_BINARY" --size-mib 64 --tasks 8 --workers 2
```
