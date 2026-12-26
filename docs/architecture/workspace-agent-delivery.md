# 执行节点原生化交付与验收

> **固定任务目录复验**　[原 IDE 继续开发、部分暂存及独立提交](fixed-task-directory-acceptance.md)记录了 B 先合入后的新流程与实测。历史报告中另开 PR 工作树的行为已移除。

> **后续实机复验**　原待确认项已由专家流程处理。首次接收的可复现失败、裁决后同一行贡献丢失、独立交付和分支推进详见[后续验收报告](expert-receipt-acceptance.md)。下文保留首次测试时的状态。

2026 年 12 月 26 日，Windows x64 与 OpenCloudOS 9 x86_64。业务 API、PostgreSQL、Redis 与托管开发目录均在原远端测试环境。桌面操作使用 NSIS 内的 Tolfane.exe、WebView2 和真实账号的 DeepSeek Harness 工作区。自动化经 WebView2 操作客户端按钮，仓库映射通过 Windows 目录选择框完成。Git、数据库和服务进程只用于核查实际结果或部署。

## 工程职责

| 入口 | 责任 | 依赖方向 |
| --- | --- | --- |
| `apps/web` | Vue 3 界面、Web 构建、Tauri 调用适配器 | 可独立构建浏览器应用。桌面能力由运行环境识别后启用 |
| `apps/desktop` | Tauri 2、原生窗口、Git、本机资源、语音与本地协同 | 消费同一 Web 产物和共享核心，保留浏览器与本机权限边界 |
| `services/control` | FastAPI、ORM、Alembic、任务与队列、会话、消息、专家验收、文档修订 | `app/workspace_node` 访问节点。托管服务启动时校验节点身份和策略 |
| `services/workspace-agent` | Axum、SQLite、Git、对象传输、仓库保养、联合执行与 Linux 沙箱 | Rust 独立进程，运行环境需要 Git，SSH 仓库还要 OpenSSH。节点本身无需 Python、Node 或桌面组件 |
| `crates/workspace-core` | 共享路径、摘要、原子文件操作、技能与会话工具 | 桌面端与执行节点共同引用，避免两端分别实现安全规则 |
| `contracts` | TS、Rust、Python 共用结构和命令清单 | 节点根据 `node/operations.json` 生成枚举，控制面核对命令名，资源服务和协同使用公共 schema |
| `integrations/workspace-joint` | OpenCode 工具钩子和 `shell` crate | JS 薄插件在 OpenCode 内运行。静态 Rust `joint-bash` 只把获准的命令交给本机节点 |

根目录 Cargo Workspace 包含 `workspace-core`、`workspace-desktop`、`workspace-agent` 和 `joint-bash`。默认成员适合无桌面的构建机，验收全量时显式使用 `--workspace`。托管节点与控制面同机部署也通过节点协议通信。本机任务仍由桌面端自己的资源服务执行，原有工作区归属字段保留在业务数据库中。

## 控制面如何调度节点

1. 控制面用管理凭证请求 `GET /health`，核对节点标识、绝对路径根、平台路径风格和存储策略。节点独占数据根，身份不匹配时拒绝接管。
2. `POST /operations` 接受请求 UUID、节点标识及 37 类命令。外层按命令校验参数，部分动作和结果仍由业务模块验证 JSON。耗时操作可用 `Prefer: respond-async` 先返回，再通过 `/operations/{id}/events` 获取逐行 JSON 状态、仓库进度及心跳。没有逐字转发 Git 原始日志。断流按 UUID 查询，取消使用 DELETE。
3. `node/store.sqlite3` 采用 WAL。相同请求重放结果，参数变化拒绝复用，取消可先于提交到达。进程重启后未确认操作不会被当成成功。超过 32 KiB 的回执按内容寻址，Zstd 压缩后和终态同事务提交，最后引用过期才回收。重投业务作业使用新请求标识，同时保留原任务锁定的 SHA。
4. 文件对象、原始资产及 Agent 副本通过专门的二进制通道传输，分块校验 SHA-256，控制面大传输使用临时文件。管理、协同和临时工具调用凭证分别校验。领域中继使用有生命周期的 WebSocket 通道，断开后撤销访问。
5. `storage` 管理工作区、物化、预览、休眠、裸仓多代切换和清理。标准 worktree 适用于多平台，XFS 仅在 Linux 使用，启用前检查同卷、FICLONE 及 Git 纳秒级变化检测。大仓休眠唤醒分批读取 Git 属性。维护尊重前台锁与 CPU 压力，候选代校验通过后才发布，未发布和退役目录通过持久状态恢复。
6. `disk` 负责会话快照、撤回、计划、规则、补丁、Skill、Claude 目录和本地协同交接。XFS 大批量快照合并落盘操作，缓存只在批次成功后提交。云端任务收尾中断时，下次提交或首次启用本地协同会核对执行终态和原会话版本，再重试原有收尾。

## 联合开发和安全边界

每个任务保留独立版本和临时联合版本。OpenCode 的读写工具开始前更新联合内容，结束后核对实际写入并计算作者自己的修改。网络重试会查询工具回执，禁止重复执行相同 Shell。Linux 监听目录变化，遇到目录替换、事件丢失等情况回退到全树核对，最终封存仍重新扫描。监听只减少重复扫描，不能消除大仓首次准备和最终核对的耗时。

- 内置 Java、Kotlin、C#、Go、Python、PHP、JavaScript、JSX、TypeScript、TSX 文法。Vue 结合 HTML 和脚本区域处理。遇到无法证明保真的投影会阻断交付。Markdown 另有章节、正文、独立稿和合稿校验。
- 工具开始、脚本执行与工具结束分别限流。协同接口只在回环地址开放。Shell 经过专属 cgroup、用户、挂载、网络、PID、IPC、UTS 命名空间与 OverlayFS。工具树校验 root 属主和权限，挂载只读，子进程清空宿主环境并降权。拒绝越界路径、软硬链接、重定向、目录遮蔽和异常设备写入。
- 沙箱不暴露宿主仓库的 Git 管理目录。只读检查命令失败会返回诊断，已确认写集为空时保留之前已封存的独立版本。未封存、写集不符或丢写仍拦截。
- 服务端联合版本不会直接下发到研发 IDE。研发人工接手过的同一文件按原任务私有输入处理。试合与实际 PR 合并仍有区别，平台不执行 push、代批或绕开外部 CI。

## 测试机与真实客户端

- 远端为原测试环境，入口 `https://<test-host>:8443`。工作区 DeepSeek Harness，Gitee fork 的 master，提交 `da0d9842537f4ce472691d53ad9467eaa5a0b0a8`，实际跟踪 25,279 个文件。测试环境 OpenCode 2.4.2，客户端显示 DeepSeek V4.1 Flash。未改动 OpenCode 源码。
- 节点运行于 `/data/traceforge`，普通用户、XFS、专用 cgroup。部署前保留原数据和服务配置副本。测试库沿用现有 PostgreSQL 业务表，在测试机一次性登记原有 1 个工作区和 3 个托管任务的节点归属，原有本机任务不做转换。**旧执行节点的历史撤回快照、联合运行状态及历史专家结论保留在备份中，未迁入新节点使用。** 未加入双读双写或旧协议入口。
- 部署时排除了两处运行时覆盖。旧的临时 systemd 配置使 OpenCode 实际加载其他版本的插件，节点端也被旧环境文件覆盖。第一次出现 URL 无效，随后出现 401。切换时同时核对进程实际环境、OpenCode 活跃插件来源、协同鉴权和真实写盘。结论以仓库核对为准。
- 未启动本机业务 API。主 API 仍关闭本机调度。需要本机 Agent 时使用测试机上的临时内网入口和专有测试配置，限制目标 IP，经 SSH 转发到测试机，客户端从本地服务设置完成检测、启动和保存。

### 同一行改动与交付

文件为 `packages/experimental/liveshare/src/owner-gateway/retry-backoff.ts`。三条任务通过客户端分别发起，运行区间重叠，均未预设工具执行顺序。

| 任务 | 实际修改 | 独立目录核对 |
| --- | --- | --- |
| A · 退避毫秒取整 | Edit 把增长值向上取整，下限为 1 | 只含 `Math.max(1, Math.ceil(state.delayMs * 2))` |
| B · 负重试计数 | Bash 调用 python3 改写计数 | 只含 `Math.max(0, state.attempt) + 1` |
| C · 上限保护 | Edit 把上限保护从 5 改到 8 | 只含 `Math.max(maxDelayMs, 8)` |

1. B 在重启中丢失上一轮的最终快照确认。修复后从原会话重新发送，服务端重试收尾，新一轮从等待恢复进入执行，无人工改库解锁。三个独立目录分别为一行删除、一行新增。C 最后一次读取的联合版本包含 A、B、C 的三处变化。停止执行的视图不会常驻刷新，下一次工具调用会重新核对。
2. 客户端显示 6 种直接合入顺序都会碰到同一行冲突，实际建议 C → A → B。C 可接收，后置任务等待基线推进。该状态仅描述此次试合，不保证未来任意 PR 无冲突。
3. 映射已有未提交改动的目录时客户端拒绝准备。改用独立干净克隆，一次接收返回通用错误，原目录无变化。再次接收成功，本机 `git diff --check` 通过，仅有 C 的保护值修改。**首次通用错误没有定位到可复现的唯一原因，无法宣称首次接收稳定性已全部验证。**
4. 在接收后开启本地协同，客户端显示已同步。模拟 IDE 把 C 的 8 改为 9，界面识别本地变更 1 个文件。向 C 只发送“把实际读到的 N 加一”，远端任务目录先出现 9，Agent 报告读到 9 并改为 10，客户端回传到原测试副本。断开协同后本机保留 10，A、B 未混入。
5. 后续让 A 和 B 同时争用增长倍数。B 使用 Python 把 2 改为 4。A 在联合目录读到了 4，先主动停笔。再次要求实际提交 3 的独立方案，工具拒绝覆盖，专家验收抽屉出现 1 条待我确认，站内信出现对应通知。保留待确认状态，未代替专家选择，也没有把审批后的自动续开发计作本次实机通过。
6. 单独的 Linux 验收脚本在隔离测试根验证 Edit 和静态 Bash 双向投影、重复执行拦截、符号链接和硬链接拒绝、互斥、撤回、多种顺序、基线推进、无仓库 Markdown 合稿预览和独立章节。该脚本直接验证协议，和上面的实际界面操作分别记录。

### 无关任务能否在有冲突时接收

D · 独立接收复核（`24a0a508-045c-4ba8-8978-980657ef5f39`）在另一个文件 `packages/util/time/src/duration.ts` 添加 `toWholeWeeks()`。第一次打开验收抽屉显示「本任务 0」，却要求 D 排在 A、B 后面，6 种冲突都发生在退避策略文件。

修复在 Rust 的 `joint/ownership.rs` 和 `joint/delivery.rs`。先对全仓贡献识别依赖边，再按同一文件、父路径与文件冲突、符号调用和专家优先顺序找出与当前任务直接或间接有关的任务。只在这个范围内计算试合顺序。仍对比目标分支、预期树、交付文件归属和版本号。变更试合缓存版本，原任务可直接刷新。新增回归对 A、B 仍需排队和 D 可以单独交付分别断言。该检查依赖能从源码和变更中观察到的关系，无法证明所有业务依赖都已识别。

重编部署后，原任务刷新显示「独立改动可接收」和 1 种无冲突顺序。通过系统选择框映射到干净的 node-A 测试副本，点击一次「接收最新代码」。客户端显示「本次代码已接收」。本机 Git 只报告一个文件新增 10 行，`git diff --check` 通过。文件 SHA-256 和远端独立目录均为 `d1fe1396ef5ba96872bd32064f64d9fc016cd2ce6f1abd6efeaf0816bbdea7c1`。A、B 仍待确认，C 的本机修改保留在 node-C。D 的首次接收成功不能解释 C 首次失败的具体原因。

### 本机任务

通过桌面端选择「本地」，在“节点原生化 · 本机整天换算”任务初始化真实 worktree。首次准备和快照约 3 分钟。点击启动后确认窗关闭，远端调度本机 OpenCode 新增 `Duration.toWholeDays()`。只修改 `packages/util/time/src/duration.ts`，新增 11 行，`git diff --check` 通过。客户端生成变更提案 v1，仅含一个文件。未提交、未推送，原开发仓库和已存在的未提交修改保留。

通过界面选择「逐仓应用补丁」并确认应用。专用测试克隆 node-B 下生成分支 `task-patch/59ebc0c1-e9a9-44a6-899f-a3910f9b15b8/v1-checkout` 的独立 worktree。HEAD 未移动，只暂存了目标文件。补丁产物和本机 Agent 工作目录内文件 SHA-256 都为 `1ba454e5237582bbb6c99be5be0b1f543be12bae839bee8f616add5c1f142494`，两个主工作树都保持干净。测试用内网入口、隧道、临时资源服务和调试客户端已关闭。远端业务服务、主节点和测试数据保留。更早的两条本机任务原本处于准备状态，未更改。

## 实测

| 指标 | 结果 | 口径 |
| --- | --- | --- |
| Linux x86_64 执行节点 | 30,404,536 字节 | musl、static PIE、strip，readelf 无 INTERP |
| Linux x86_64 joint-bash | 594,712 字节 | 同上，按命令运行，无常驻进程 |
| 进程启动至健康接口成功 | 144.76 ms 中位数 | 5 个新进程与新数据根，197.98、144.76、176.40、119.05、75.43 ms。未清空系统页缓存 |
| 启动 1 秒后 RSS | 8,556 KiB 中位数 | 仅读取健康接口。真实多任务运行中观察过约 100 MiB，后者不是空载值或峰值保证 |
| Tree-sitter | 1,231 次合并/秒，4,922 次解析/秒 | 2 个线程，20,000 次三方合并，80,000 次解析，16.253 秒。微基准不包含 Git、网络或模型耗时 |
| XFS 模板复用 | 3.351 秒，检出最大 1.519 秒，Git 状态最大 14 ms | 64 MiB 存储夹具，8 任务、2 并发、3 个模板，逻辑 512 MiB，文件系统增加约 2.49 MiB，FIEMAP 确认共享区段 |
| Windows x64 NSIS | 28,900,975 字节 | API 语音模式，包内 Tolfane.exe 35,093,504 字节。安装包清单检查及解包成功，客户端由该二进制启动 |

表内进程、内存、二进制和解析数据取最后构建。此前一版同机实测中位启动 101.05 ms、空闲 RSS 8,756 KiB，同样的解析基准耗时 11.685 秒，约 6,846 次解析/秒。两轮服务器负载未固定，无法把差异归因于试合范围变更。

Linux 交付包 `output/monorepo/workspace-agent-linux-x86_64.tar.gz` 为 8,235,004 字节，包含 workspace-agent 与 workspace-joint 目录下的 joint-bash、index.js、package.json。解包核对文件名、可执行权限和字节内容。四个文件的 SHA-256 均与远端实际部署一致。归档 SHA-256 为 `48e5aa7487ff3719654021f499808f76e0dc05830635a68bd66b459fa5bdfe9b`。

XFS 合成夹具只用于量化磁盘共享，真实协同结论来自完整的 deepseek-harness 工作区。首次接收、首次本机快照、等待本机权限或模型响应仍会影响端到端时间，没有在同一负载下对旧版做成对性能测试。

## 原测试覆盖迁移

原有测试按行为分层核对。原节点目录共 53 个文件已移除。对照之前的文件清单，控制面应用目录除原节点以外的文件、Vue 业务源码都能在新位置逐个找到。桌面子目录锁文件已统一到根目录。

原控制面有四个测试文件改了归属。`test_workspace_host.py` 拆至 `test_workspace_agent.py` 和原生模块，`test_workspace_repo_cpu.py` 的 cgroup v1 与 v2 覆盖迁至 `storage/cpu.rs`，`test_delivery_order.py` 和 `test_languages.py` 分别迁至 `joint/tests/delivery_trials.rs` 和 `joint/tests/projections.rs`。

下表给出复查入口，不能将新旧用例数量直接等同。已废弃的磁盘文件名、进程锁格式和旧 HTTP 字段没有保留相应的兼容断言。

| 原关注点 | 当前验证入口 |
| --- | --- |
| 托管节点身份、技能、远端 refs、凭证、幂等、取消、进度、对象和补丁 | 控制面 tests/task/test_workspace_agent.py，Rust server、binary 和 disk 测试 |
| 工作树归属、XFS 策略、原始文件与索引、任务冷存储、多仓失败重试、预览撤销、多代 GC、引用保留 | Rust storage/tests.rs、storage 下的重试测试、disk/tests.rs。另用 Linux XFS 实机验证 |
| 同表达式独立编辑、嵌套、词法保真、错误归属、并发重定位 | Rust joint/tests/projections.rs 和 workflow.rs |
| Shell 刷新、脚本不重放、权限、链接、实际写集、丢回执与崩溃恢复 | Rust sandbox/linux.rs、joint/tests/permissions.rs、recovery.rs 及 tools/acceptance/joint.py |
| 撤回、部分先合入、变更基线、依赖与冲突阻断、专家结论、过期版本拒绝 | Rust joint/tests/workflow.rs、delivery_trials.rs，控制面 tests/workspace_collaboration 下 test_joint、test_joint_inventory、test_joint_behavior、test_expert 与验收测试 |
| 文档与知识、领域工具 | Rust joint/tests/documents.rs，控制面 tests/asset/test_joint_resolution_proposals.py、tests/agents/test_domain_tool_channels.py 及文档协同相关用例 |

## 配置和清理清单

| 范围 | 文件与处置 |
| --- | --- |
| 根目录 | 新增 Cargo.toml、Cargo.lock、package.json、package-lock.json 和 .dockerignore。调整 .gitignore、pyrightconfig.json、README.md。npm workspaces 管理 Web、桌面打包和契约，Cargo 管理四个 crate |
| 启动 | start.bat、close.bat 共用 tools/dev.ps1，支持 node、控制面、Web 和桌面按需运行。执行节点单独启动和停止不依赖本机业务服务 |
| Web | apps/web 下 package.json、vite.config.ts、vitest.config.ts、tsconfig*.json、.gitignore、README.md，及工具、测试和契约引用。浏览器与桌面共用源码，桌面构建额外包含绘图入口 |
| 桌面 | apps/desktop 下 Cargo.toml、build.rs、tauri.conf.json、package.json、scripts/build-tauri.mjs、scripts/verify-installer.ps1、scripts/speech 和 README.md。随成员迁移 capabilities、图标和资源，离线模型按选项准备。发布路径为 `apps/desktop/release/tauri/` |
| 共享契约 | contracts 下的 schemas、generated、generate.mjs、validate.ts、schemas.ts、collaboration-delta.ts、node/operations.json，及各语言的引用、命令一致性检查 |
| 控制面 | services/control 下 .env.example、.gitignore、requirements*.txt、alembic.ini、pytest.ini、ruff.toml、check_file_lines.py、benchmarks、测试入口和 README.md。部分配置仅移动。控制面的 package.json 和锁文件仍供 API Mock 的 mockjs 使用 |
| 执行节点 | services/workspace-agent 下 Cargo.toml、build.rs、src、环境示例和部署说明。crates/workspace-core 提供共享库。integrations/workspace-joint 管理插件和 shell 构建，tools/acceptance 提供实机脚本 |
| 容器 | deploy/docker 中 control.Dockerfile、web.Dockerfile、workspace-agent.Dockerfile、docker-compose.yml、.env.example、.gitignore 和 README.md。核对 nginx/default.conf、数据库镜像与路由。更新 deploy/search/README.md 的 profile 组合 |
| 自动化 | .github/workflows/desktop-packages.yml、file-line-limit.yml、native.yml，tools/check-file-lines.mjs 和 tools/tests/check-file-lines.cases.mjs |
| 本机配置 | 开发用环境文件随模块移动，内容摘要与迁移前一致，未加入版本控制。测试目录的 .env.test 是原有离线测试配置。构建目录、私有环境文件、语音资源、输出和临时文件均有忽略规则 |

清理了原前后端顶层目录，去掉 Python 托管节点、进程内托管入口、Python Shell 包装器、Python 的 Tree-sitter 文法依赖、废弃容器入口和旧安装包路径。数据库中表示托管节点归属的业务字段没有为了改目录而重命名。控制面和验收脚本仍使用 Python，OpenCode 加载 JavaScript 工具钩子，三者均不在 Rust 节点进程内运行。

## 验收记录

| 操作 | 实际结果 |
| --- | --- |
| `cargo fmt --all -- --check`，`cargo clippy --workspace --locked --all-targets -- -D warnings` | Windows 通过。Linux musl 对节点和 Shell 另行运行 Clippy |
| `cargo test --workspace --locked --no-fail-fast` | 合计 153 项通过，其中执行节点 86 项、共享库 1 项、桌面端 66 项，1 个手工吞吐基准在 Linux 单独执行。MSVC 链接器输出创建导入库的中文信息，部分测试构建显示 linker_messages，Clippy 零告警 |
| `cargo build --locked --profile node --target x86_64-unknown-linux-musl -p workspace-agent -p joint-bash` | WSL 交叉构建。两个可执行文件通过静态链接检查 |
| 远端普通服务账号，`TEST_XFS_ROOT` 指向独立 XFS 根，执行 Linux 测试二进制 | 93 项通过，另行显式运行默认忽略的 1 个吞吐基准。包含真实双存储、GC、挂载及沙箱相关测试 |
| 控制面客户端与隔离节点 | Linux 上 tests/task/test_workspace_agent.py 和 tests/agents/test_domain_tool_channels.py 共 21 项通过。tools/acceptance/joint.py 的四组验收通过 |
| `ruff check services/control`，`ruff format --check services/control`，`python services/control/check_file_lines.py` | 通过。1,057 个文件符合格式，行数检查覆盖 1,053 个文件 |
| services/control 中 `python -m pytest tests -n 3 --dist=loadfile -q --tb=short -r fE --durations=10` | 2,661 项和 26 个子测试通过，140 项跳过，耗时 1,064.35 秒。全量当时有 1 条 SQLAlchemy 弃用警告，已调整测试查询，将该警告作为错误复跑对应文件 8 项通过。未将跳过项或需显式启用的外部服务测试计为通过。全量测试启动早于最后一次 Rust 试合修复，修复后复跑了两端 Rust 全套、远端协同脚本和原任务接收 |
| `node --test tools/tests/check-file-lines.cases.mjs` 与 `node tools/check-file-lines.mjs` | 7 个检查器用例通过，1,211 个项目文件符合行数限制 |
| `npm test -- --maxWorkers=3 --minWorkers=1` | 214 个文件，1,417 项通过，含启动确认框的状态回归 |
| `npm run build` | vue-tsc 类型检查和 Vite 生产构建通过，存在大分块提示 |
| `npm run build:desktop -- --bundles nsis`，`apps/desktop/scripts/verify-installer.ps1` | API 语音模式，打包及安装包检查通过。使用解包后的 Tolfane.exe 执行实测，未覆盖安装向导、卸载与离线模型推理 |
| `tools/dev.ps1 check`，`start.bat node`，`close.bat node` | 入口检查和带鉴权的独立节点启停通过。未启动本机业务后端 |
| Docker 和工作流 | Compose 配置展开覆盖默认节点、节点与搜索、全部 profile。三份工作流已解析并检查命令。测试机复用已有控制面镜像依赖层，离线重建应用层，PostgreSQL 18 的 Alembic 版本为 `c6ef9712a04d`，未增加业务表迁移 |

### 复跑最终节点

Windows 附加复跑了托管任务、领域工具、联合开发、专家验收和阅读撤回相关 7 个测试文件，34 项通过，10 项需要 Linux XFS。为避免与全套数据重复计算，此处单列复跑结果。

Linux 用无外部网络的验收容器，节点和控制面测试客户端同在容器内，以普通服务账号访问专用 XFS 试验根。只读挂载源码和二进制。实际出现过只读源码目录无法存放传输文件、系统 Git 未通过纳秒探测、隔离环境未加载 pytest 异步插件等错误。保持校验开启，指定独立传输目录、挂载原节点 Git 2.56.1，加载测试依赖后复测，两种存储策略合计 21 项全部通过，用时 19.33 秒。控制面客户端文件与已部署服务摘要一致。

在具备依赖的 Linux 仓库根目录，可用以下命令复跑相同两组客户端用例。提前准备专用的 `TEST_XFS_ROOT`，确保 `PATH` 中的 Git 支持 `USE_NSEC`，不要把业务数据根用作测试目录。

```sh
export WORKSPACE_AGENT_BINARY="$PWD/target/x86_64-unknown-linux-musl/node/workspace-agent"
export WORKSPACE_TRANSFER_TEMP_DIR="$(mktemp -d)"
cd services/control
python -m pytest -n 0 -q tests/task/test_workspace_agent.py tests/agents/test_domain_tool_channels.py
```

### 核查边界

- 测试期间发现并处理了启动校验桩未更新与预输入 WebSocket 用例误读状态帧的问题。保留节点身份校验和文档正文断言。修复过的控制面用例单独复跑 22 项通过。
- 没有在本机启动 Docker 业务栈，没有做全部镜像从零联网构建，也没有实际触发 GitHub Actions 或 macOS 运行。Linux 执行节点与 Windows 桌面分别在真实目标系统验证。
- 此次桌面证据覆盖任务、仓库、联合开发、站内信、验收抽屉、本地协同、本机任务和补丁。未逐页验收所有业务域，也没有向外部 Gitee 仓库提交、推送、建立或批准 PR。不能据此承诺所有平台与全部历史行为无遗漏。
- 40 张 1440 × 960 原始截图在本次交付目录 `output/monorepo/desktop-evidence.html` 内嵌保存，按流程分组，已离线逐张解码，并实测放大与 Esc 关闭。截图中出现实际工作区、任务和本机路径，仅供内部审查。安装包、Linux 归档、截图及测试日志均未加入源码版本控制。
