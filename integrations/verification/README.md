# 组合验证 Runner

任务在各自的工作树开发。稳定版本形成局部碰撞组后，执行节点把验证输入和回执持久化到本机 SQLite。Runner 从自己的构建环境主动拉取，平台不会执行仓库命令，也不会把回执当成合入许可。原有 PR/MR、人工审批和外部 CI 继续生效。

## 仓库接入

在目标分支提交 `.tolfane/verify.yaml`。下面的命令仅示意该仓库自身提供的脚本。

```yaml
enabled: true
compile: "npm run typecheck"
tests: "node ci/affected.mjs {files}"
timeout_seconds: 120
```

- 工作区负责人或专家可以在任务详情的仓库设置、冲突验收卡中按仓库覆盖配置。恢复仓库配置会撤销覆盖。每次保存都有独立修订号。任务未合入的 YAML 不能给自己指定命令。
- 仅接受上面四个字段。启用时至少提供一条命令，每条最多 1,024 字节，超时 1～1,800 秒，默认 120。无配置或关闭时显示未配置，非法、超时和环境不可用均不会显示通过。单任务和没有组合的任务不会猜测命令启动构建。
- `{files}` 是独立参数，每个仓库相对路径展开成独立的 `./路径`。由外部执行器按自身工具链解析参数。禁止执行拼接了文件名的 shell 源码。处理删除、特殊文件、重叠修改及路径边界是构建环境的责任，不能证明组合正确时返回 `unavailable`。

## 鉴权和版本

在节点进程中注入 `SHADOW_RUNNER_WORKSPACE` 和独立生成的 `SHADOW_RUNNER_TOKEN`（至少 32 字节）。本版每个节点凭据只绑定一个工作区。未配置凭据时拒绝请求。只向构建机暴露以下三个 HTTPS 接口，所有请求使用 `Authorization: Bearer <token>`，后两项还须发送 `X-Runner-Lease`。不要分发执行节点控制令牌，禁止把密钥和租约写到仓库、日志或专家摘要。

| 请求 | 行为 |
| --- | --- |
| POST `/verification/pull`，请求体 `{}` | 无任务返回 JSON null。有任务时独占领取到截止时间。并行消费者不会重复领取同一版本。 |
| GET `/verification/{version}/blobs/{task}/{sha256}` | 返回此版本、此成员变更中列举的原始字节。未列举、已完成或超过期限不可读。客户端复核 SHA-256。 |
| POST `/verification/{version}/result` | UTF-8 JSON。首次写入或相同回执重投返回 204。版本变化、租约不符、迟到或相互矛盾返回 409。超长 413，格式或 URL 与正文版本不一致 422。 |

领取结果的 `version` 绑定 `workspace`、`repository`、`branch`、完整目标提交 `target`、配置修订号 `configuration`、`profile`、变更路径集合 `files` 和 `members`。成员以任务 ID 为键，含 `head/job/generation/epoch`、符号范围 `symbols` 和按仓库相对路径索引的 `changes`。值为 `[sha256, executable]`，删除为 null。对象模板见 `objects`。另附 `lease` 和 `deadline_ms`（Unix 毫秒）。超时从入队开始，消费方故障后不沿用过期租约，重新触发需要新版本。

Runner 在自己的临时目录从可信源检出精确的 target，对每个成员分别重建修改，按仓库的合并和测试规则生成组合树。不要依次覆盖同一文件。删除、重叠或不支持的组合必须有明确处理。构建结果与 PR 合入相互独立。示例回执如下。

```json
{
  "version": "<原样回传领取的版本>",
  "status": "failed",
  "summary": "组合后，分页超时没有传给重试调用方",
  "commands": ["node ci/affected.mjs"],
  "cases": ["分页超时后不再重试"],
  "elapsed_ms": 1840,
  "provider": "build-farm",
  "diagnosis": "检查重试调用的第二个参数"
}
```

上限 8,192 字节。状态只允许 `passed/failed/unavailable/skipped`，前两种须有命令。摘要和可选诊断各至多 360 字符，命令最多 12 条，用例最多 32 条，每条至多 240 字符，不能含控制字符。标识限 64 位字母数字和 `_.-`，保留 `platform`。耗时是非负整数毫秒，不能超过配置预算。只在失败时允许诊断。提交时重新检查成员封存版本、参与状态、目标提交及配置。

## 实现边界

[runner.py](runner.py) 是 Python 3.10+ 标准库适配器。外部实现 `VerificationProvider.verify(job, blob)`，在隔离构建机上使用自己的凭据、依赖和超时控制。GitLab、Jenkins、K8s Job 可在各自的工作进程执行以下调用。

```python
runner = Runner(url, token)
job = runner.pull()
if job:
    receipt = runner.verify(job, provider, diagnosis)
    runner.submit(job, receipt)
```

可选 `FailureSummary.explain` 只读失败事实，输出一段文本。异常、空结果不会改写原始判定。请先脱敏，再发送给任何外部诊断器。测试专用 [模拟执行器](../../experiments/workspace-engine/turn-tools/mock_verification.py) 校验只读对象、参数和回执协议，不执行任意仓库命令，不代表真实 CI 通过。测试机使用同主机私网桥接，SDK 默认只允许 HTTPS。
