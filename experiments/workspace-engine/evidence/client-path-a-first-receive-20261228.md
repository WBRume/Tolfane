# Path A 客户端首次接收验证记录

日期 2026-12-28

## 客户端状态

- Tauri 客户端已在本机启动，当前保持最小化，不抢占前台窗口
- 登录账号 `工作区测试账号`
- 当前工作区 `原目录交付 · 1227`
- 远程服务 `qa-host`
- 客户端未启动本地业务后端

## 真实前端流程

1. 通过客户端新建任务 `客户端 Path A 首次接收验证`
2. 选择服务器执行并开启本地协同
3. 任务创建弹窗消失耗时约 1.01 秒
4. 首次接收暴露失败，界面显示本地 HEAD 不一致和本地仓库不干净
5. 保留原目录创建任务工作树仍失败，底层错误为任务基线提交无法从本地 Gitee remote 获取
6. 修复客户端后重启最小化客户端
7. 通过真实客户端的 Tauri 本地协同执行链路再次创建任务工作树
8. 工作树创建成功，耗时 9.06 秒

## 根因与修复

任务基线 `9e1b6cd8f724316026913eb484fe3d0001d994af` 是远端任务 Git 服务生成的提交。它的父提交是本机仓库 HEAD `da0d9842537f4ce472691d53ad9467eaa5a0b0a8`，但该提交尚未进入用户的 Gitee remote。旧逻辑只从配置 remote 取提交，因此首次接收报出 upload-pack not our ref。

Rust 检出逻辑现在先使用任务仓库 URL 获取任务基线，再以用户配置 remote 作为兜底。身份校验仍然使用用户配置 remote，原目录不会被修改。新增测试覆盖任务仓库有提交、配置 remote 没有提交、源目录存在未提交文件的场景。

同时移除了服务端对 OpenCode workspace-joint 插件的启动等待。Agent 的插件、网络、MCP 和 RAG 由 OpenCode 部署自身决定，平台只负责任务工作树和交付安全校验。

## 数据完整性证据

- 原目录 HEAD 仍为 `da0d9842537f4ce472691d53ad9467eaa5a0b0a8`
- 新任务工作树 HEAD 为 `9e1b6cd8f724316026913eb484fe3d0001d994af`
- 原目录未提交文件未被清理或改写
- 新工作树路径为 `G:\proj\deepseek-harness-task-473524c3c71c`
- Rust 本地协同 precheckout 测试 9 个通过，1 个按要求忽略

## 尚未完成的部分

本轮真实客户端的 Agent 会话已经启动，但远端 DeepSeek 请求仍处于执行中，尚未产生最终模型文本和文件交付。因此本记录不把它表述为完整模型交付成功，也没有虚构三 Agent 全流程或专家裁决结果。现有截图保留了首次失败、修复后客户端会话和 Agent 启动状态。

## 截图

- `output/playwright/desktop-task-review-local-collaboration.png`
- `output/playwright/desktop-task-created-after15s.png`
- `output/playwright/desktop-task-started-after-fix.png`
- `output/playwright/desktop-task-agent-after-plugin-fix.png`
- `output/playwright/desktop-collab-drawer-after-fix.png`
