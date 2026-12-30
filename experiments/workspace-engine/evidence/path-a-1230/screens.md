# Tauri 原图索引

每个链接均指向 WebView2 原始截图。[逐图校验值](screens.jsonl) 记录本机采集毫秒时间、像素和 SHA-256。

## 固定执行器

| 场景 | 原图 |
| --- | --- |
| 建立上游期限策略 | [V1-P-create](screens/V1-P-create.png) |
| 下游正在执行命令 | [V1-K-running](screens/V1-K-running.png) |
| 上游第二轮执行期间下游开轮 | [V1-open-pin](screens/V1-open-pin.png) |
| 下游仍使用第一版 | [V1-still-pinned](screens/V1-still-pinned.png) |
| 单向父版本和依赖卡 | [V1-pinned-card](screens/V1-pinned-card.png) |
| 新一轮读到第二版 | [V1-updated](screens/V1-updated.png) |
| 未配置组合验证 | [V1-skipped](screens/V1-skipped.png) |
| 在现有抽屉设置验证命令 | [V1-config](screens/V1-config.png) |
| 等待外部验证超时 | [V1-timeout](screens/V1-timeout.png) |
| 组合通过证据 | [V1-pass](screens/V1-pass.png) |
| 组合失败提示 | [V2-failed-card](screens/V2-failed-card.png) |
| 专家抽屉的用例与诊断 | [V2-expert](screens/V2-expert.png) |
| 上游接收 | [V1-P-receipt](screens/V1-P-receipt.png) |
| 零写入复核 | [V1-P-empty](screens/V1-P-empty.png) |
| 第三任务起点 | [V3-initial](screens/V3-initial.png) |
| 第一次推进后接收 | [V3-advanced](screens/V3-advanced.png) |
| 上游已合入的提示 | [V1-parent-merged](screens/V1-parent-merged.png) |
| 下游提取独立补丁 | [V1-K-after](screens/V1-K-after.png) |
| 第二次推进后原目录 | [V3-K-advanced](screens/V3-K-advanced.png) |
| 短程上游本地接收 | [V5-TW-folder](screens/V5-TW-folder.png) |
| 切换到主干跟进的建议 | [V5-short](screens/V5-short.png) |
| 第二轮验证未自动引入上游 | [V5-guard-round2](screens/V5-guard-round2.png) |
| 手动指定依赖 | [V5-manual](screens/V5-manual.png) |
| 按指定依赖运行 | [V5-manual-active](screens/V5-manual-active.png) |
| 操作解除依赖 | [V5-detach-next](screens/V5-detach-next.png) |
| 解除后再开一轮 | [V5-detached-done](screens/V5-detached-done.png) |
| 确认独立状态 | [V5-independent](screens/V5-independent.png) |

## 真实 OpenCode 与交付

| 场景 | 原图 |
| --- | --- |
| 新建真实帧计费任务 | [R6-U-create](screens/R6-U-create.png) |
| 新建真实发送限额任务 | [R6-D-create](screens/R6-D-create.png) |
| 上游第一轮 | [R6-U-seal](screens/R6-U-seal.png) |
| 下游第一轮 | [R6-D-seal](screens/R6-D-seal.png) |
| 识别提供方和调用方 | [R6-edge](screens/R6-edge.png) |
| 真实工具进度 | [R6-progress-fixed](screens/R6-progress-fixed.png) |
| 正在写入 | [R6-writing](screens/R6-writing.png) |
| 实测使用版本一 | [R6-D3-checked](screens/R6-D3-checked.png) |
| 查看绑定的上游 | [R6-pinned](screens/R6-pinned.png) |
| 上游第二轮完成 | [R6-U2-done](screens/R6-U2-done.png) |
| 正文之前出现工具状态 | [R6-d4-tool](screens/R6-d4-tool.png) |
| 实测使用版本二 | [R6-D4-result](screens/R6-D4-result.png) |
| 上游第三轮正在运行 | [R6-u3-active](screens/R6-u3-active.png) |
| 下游看到撤回 | [R6-withdrawn](screens/R6-withdrawn.png) |
| 检查上游文件已经移出 | [R6-removed-files](screens/R6-removed-files.png) |
| 独立运行测试与打包 | [R6-D-solo](screens/R6-D-solo.png) |
| 创建时启用本地协同 | [R6-S-create](screens/R6-S-create.png) |
| 追踪序号执行中 | [R6-S-progress](screens/R6-S-progress.png) |
| 首次接通 | [R6-S-connected](screens/R6-S-connected.png) |
| 交付复核通过 | [R6-S-received](screens/R6-S-received.png) |
| 真实四文件差异 | [R6-S-diff](screens/R6-S-diff.png) |
| 下游单独接收 | [R6-D-receive](screens/R6-D-receive.png) |
| 空接收 | [R6-D-empty](screens/R6-D-empty.png) |
| 云端已追平且本机尚未更新 | [R6-D-ready](screens/R6-D-ready.png) |
| 原目录两端基线一致 | [R6-D-advanced](screens/R6-D-advanced.png) |
| 客户端重启后复核 | [R6-D-restart](screens/R6-D-restart.png) |
| 恢复为跟随仓库 | [R6-default](screens/R6-default.png) |
| 第二次原目录追平 | [R6-D-at-S3](screens/R6-D-at-S3.png) |
| 模型自报数和实际 pytest 计数的差异 | [R6-S-verified-ui](screens/R6-S-verified-ui.png) |

## 保护动作与异常样本

| 场景 | 原图 |
| --- | --- |
| 主动停止上游，确认中断提示 | [R6-stopped](screens/R6-stopped.png) |
| 检出到旧目录时保护本机修改 | [R6-dirty-protected](screens/R6-dirty-protected.png) |
| Markdown 合稿暂不可用，未计作正向通过 | [V5-TW-ide](screens/V5-TW-ide.png) |
| 固定执行器撤下后旧模型加载失败，未计作正向通过 | [V3-reopened-negative](screens/V3-reopened-negative.png) |
