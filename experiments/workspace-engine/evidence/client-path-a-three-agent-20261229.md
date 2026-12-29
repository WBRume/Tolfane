# 客户端三 Agent Path A 真实验证记录

日期 2026-12-29

## 环境

- Tauri 客户端 `workspace-desktop.exe` 已启动并保持最小化，窗口没有抢占前台。
- 登录账号 `工作区测试账号`，工作区 `原目录交付 · 1227`，工作区 ID `8de13161-6576-4fa9-b2b3-aa6a4a502dd3`。
- 云端服务和三个 OpenCode Agent 使用远程主机 `qa-host`，仓库为 deepseek-harness。
- 没有启动本地业务后端。

## 真实客户端操作

三个任务均通过 Tauri 客户端的任务创建和会话输入完成。

| 任务 | ID | 负载 | 观察到的结果 |
| --- | --- | --- | --- |
| PathA-S-上限保护 | `1d485011-5bb0-4bc0-ac80-6b5c7246c5ae` | 修改 `retry-backoff.ts` 的退避表达式并补测试，作为短程任务 | Agent 产生 2 个文件的独立变更，随后启用本地协同 |
| PathA-L1-连接策略 | `6c1e1b8e-2c0c-432f-b174-6e32286a117c` | 同一表达式改为按失败次数和上限计算，并补测试 | Agent 产生 2 个文件的独立变更，并完成多轮继续开发 |
| PathA-L2-随机退避 | `46a5cef3-5946-42e8-8a92-036ddc4d1688` | 同一表达式加入随机退避、上限、测试和 README | Agent 产生多文件独立变更，并完成多轮继续开发 |

L1、L2 在第二轮和第三轮通过客户端继续输入需求，并保持执行一段时间以覆盖长程任务和短程任务并行的情况。S 在 L1、L2 仍执行时通过客户端打开本地协同。

## 已验证的 Path A 阶段

1. 三个真实 Agent 均通过客户端接收需求并在远程工作树中产生文件变更。
2. S、L1、L2 的变更分别保存在各自任务的联合工作树和 immutable delta 中，没有把一个任务的文件写入另一个任务的目录。
3. L1、L2 仍在执行期间，S 的客户端出现了真实的冲突候选。冲突包含同一方法的同一表达式，客户端显示参与任务和两次组合检查失败。
4. 专家证据曾短暂生成，包含 S、L1、L2 三个候选的源码投影和人类可读的表达式差异。
5. 之前的独立接收验证已经测得首次接收成功耗时 9.06 秒。此次三 Agent 并发场景没有形成可提交的首次接收耗时，因为本地协同租约在后续阶段过期，客户端转为“验证不可用”。

## 未完成阶段和真实失败证据

任务结束后，联合证明缓存成了 `status=unavailable`，专家接口不再返回可审核行，客户端显示“验证不可用”。截图中同时出现“desktop lease expired; reclaim the driver before continuing”。这意味着当前实现没有把专家候选和证明失败原因稳定保留到任务终态，不能宣称专家裁决、自动续开发、基线推进和独立交付已完成。

为了定位该问题，我准备在 Rust 证明阶段增加失败原因日志。Windows 本地构建可以通过，但远程节点需要 Linux 构建产物，不能把 Windows 二进制上传到 XFS 节点。远程节点在重新编译期间停止响应 SSH 和健康检查，因此本轮没有部署诊断构建，也没有伪造后续成功结果。

远程工作树本身没有丢失。通过 Agent 进程所在的挂载命名空间检查，三个 `joint-work` 下都仍然存在完整的 `deepseek-harness-1226` 文件树。失败点在证明阶段和租约状态，不是文件内容消失。

## 截图

- 当前客户端状态截图 [three-agent-path-a-current.png](../../../output/path-a/screens/three-agent-path-a-current.png)
- 服务恢复后客户端截图 [client-after-service-recovery.png](../../../output/path-a/screens/client-after-service-recovery.png)，可见本地协同已开启、差异文件可读，但联合状态仍显示“合稿暂不可用/验证不可用”。
- 之前首次接收成功截图 [desktop-task-started-after-fix.png](../../../output/playwright/desktop-task-started-after-fix.png)
- 之前协同抽屉截图 [desktop-collab-drawer-after-fix.png](../../../output/playwright/desktop-collab-drawer-after-fix.png)

## 结论

本轮真实验证确认了三 Agent 独立写入、同方法冲突候选生成以及客户端冲突展示。远程主机失联前没有完成专家裁决及其后的自动续开发、基线推进和独立交付闭环。当前报告保留失败状态和截图，后续恢复远程主机后应先部署证明错误保留和租约恢复修复，再重新执行专家裁决到独立交付，不应沿用本轮 `unavailable` 缓存作为成功证据。

## 宕机恢复与健壮性验证

### 失联时间线

- 远程主机 `qa-host` 在 2026-12-29 00:12:33 停止上一轮启动记录，用户在 00:34 左右完成重启。重启后的 `uptime`、`last -x` 和 `journalctl --list-boots` 均能相互印证这段时间线。
- 上一轮内核日志没有发现 `Out of memory`、`Killed process`、hung task、XFS I/O error 或 kernel panic。因此无法把宕机归因于某一个已记录的内核故障。
- 但 `sar` 在 23:20 记录到高峰队列和磁盘活动，交换进出持续升高，随后 `containerd` 多次报 `context deadline exceeded`，Docker 健康检查连续超时，并出现 `Could not send KILL signal to container process`。这组证据更符合 CPU、内存回收和磁盘 I/O 争用把宿主机拖到不可响应，而不是应用返回一个普通错误。

### 本轮操作中的风险

我在这台只有 4 vCPU、3.6 GiB 内存、2 GiB swap 的测试机上启动过未限并行度的远程 `cargo build --release -p workspace-agent`。构建目录包含约 1.011 GiB 的 `target` 产物，并与 XFS 工作区、Docker 和三个 Agent 共用磁盘。虽然日志没有证明这条命令单独触发了内核级故障，但它是本轮最危险的资源操作，和后续高 I/O、containerd 超时的时间段一致，应视为高可信诱因。

### 重启后的两个恢复缺口

1. `agent-eval-frontend-1` 保留了已经不存在的容器地址 `172.20.0.3:8443`。`traceforge-public-https.service` 因此无法恢复公网入口。重建 frontend 容器并重新挂入 `traceforge-public-edge` 后，HTTP 80、HTTPS 8443 和客户端 API 请求恢复。
2. `billing-qa-redis-1` 处于 exited，API 的分布式锁后端报 `Redis lock backend unavailable and local fallback is disabled`，导致协同 review/diff 返回 500。仅启动这个既有 Redis 容器后，健康检查为 healthy，`redis-cli ping` 返回 `PONG`，review/diff 恢复 200。

这两个问题都属于重启恢复链路缺口，和 Agent 业务逻辑无关。此次没有启动本地业务后端，也没有重新编译或替换远程 workspace-agent。

### 清理与当前资源

- 仅删除了不被运行中服务使用的旧远程构建目录 `/opt/traceforge-deploy/releases/path-a-native-20261228/src/target`，释放约 1.011 GiB。
- 执行 `docker builder prune -af`，仅清理 BuildKit 构建缓存，释放约 3.783 GiB，没有删除镜像、容器、工作区或任务数据。
- 磁盘占用从 91% 降到 84%，剩余约 6.5 GiB。当前服务、三个任务工作区和本轮测试数据均保留。

### 恢复后的真实客户端检查

- Tauri 客户端仍保持最小化，窗口检查为 `Iconic=True`、`Foreground=False`，没有抢占当前前台工作。
- S 任务通过客户端重新开启本地协同，`enabled=true`、`driver_connected=true`。差异接口通过客户端刷新后返回 200，6 个文件的差异可以继续阅读。
- 当前联合状态仍是 `status=unavailable`、`sync_phase=DELIVERY_PENDING`，专家接口返回空数组。客户端仍显示“合稿暂不可用/验证不可用”。这证明服务已经恢复，但也证明旧联合轮没有被安全恢复为可审核状态。
- 因为没有生成新的专家候选，不能把这次恢复宣称为专家裁决、自动续开发、基线推进或独立交付闭环成功。原有失败数据保持不变，未被覆盖。

### 新一轮客户端输入记录

服务恢复后，三个任务都通过真实客户端收到新的业务需求并完成了模型回合。S 在约 01:04:17 提交上限保护需求，01:05:13 完成。L2 在约 01:06:47 提交抖动上限需求并完成。L1 在约 01:07:10 提交最小延迟需求，01:08:27 完成。远程 workspace-agent 日志能看到对应的 snapshot、joint prepare、checkpoint 和 capture 操作，但这些回合没有形成可审核的专家行，也没有生成可宣称干净交付的 PR。

### 健壮性结论

本次事故把平台健壮性问题分成了三层。第一层是宿主资源保护，未限流的远程 Rust release 构建和持续高 I/O 任务不能与线上测试 Agent 共享小规格主机。第二层是依赖恢复，公网 frontend 和 Redis 锁后端都需要可验证的重启后自愈与就绪门禁。第三层是业务状态恢复，驱动重新连接后不能只恢复文件读取，还必须持久化联合轮、专家候选和可交付状态，遇到 `unavailable` 时要给出可恢复动作并阻止误交付。此次已经完成第一轮证据采集和无损恢复，后两层仍是明确的未完成项。

### 后续闭环修复边界

- 构建和测试执行必须进入带 CPU、内存、I/O 配额的独立队列，禁止在工作区宿主机直接运行未限并行度的 release 编译。
- frontend、Redis 锁后端和公网入口需要统一的重启后就绪探针。探针失败时，客户端应显示“服务恢复中”，不能让旧 lease 进入不可解释的 `unavailable`。
- 联合轮、专家候选、影子检查结果和交付凭证需要在服务重启后可重放。恢复成功后才允许继续专家裁决和自动续开发，恢复失败必须保留可审计的阻断原因。
- 在上述修复部署前，本轮 `status=unavailable` 数据只作为失败样本保留，不能拿来生成 PR 或标记独立交付成功。
