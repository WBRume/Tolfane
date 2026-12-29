# Path A 原生写入验证记录

日期 2026-12-28

## 验证范围

- 远程主机 `qa-host`
- XFS 数据根 `/data/traceforge`
- deepseek-harness 基线 `03f58a161d3cd92b21ef6e94d07ab741aeb1473f`
- 三个独立任务工作树 `patha-a`、`patha-b`、`patha-c`
- 三个真实 OpenCode 2.4.2 会话，默认模型 `volcengine-plan/volcengine/deepseek-v4.1-flash`

## 实际结果

三个会话同时从各自工作树启动。任务需求分别覆盖长程重连策略、短程退避与授权失败处理、跨文件超时与取消传播。三个工作树都直接产生了实际文件改动，均包含共同目标文件 `packages/mcp/mcp-client/src/connection.ts`，同时保留各自独立的测试和文档改动。三个工作树的目标文件 SHA-256 分别为

- A `924c3f0f86578ecd083f2c783857920cd38c45d6a51ddfb7930f16dcfd083c9e`
- B `d20c57137cda6e13c0edcbaff1bcd7df214e8e83570cd09465f04c291d142f51`
- C `81681bb63f578b202ec4083f5693c0587d01b1fe51647eaab5b9f42293eefe6f`

三个工作树的 `git diff --check` 均通过。会话完成文件写入后已停止，未执行提交。远程没有发生跨工作树写入。

远程 Rust 工作区服务保持 active。健康检查返回 200，策略为 `xfs_reflink`。旧的 `WORKSPACE_JOINT_*` 配置没有残留。旧 `/joint/exec` 入口返回 404。OpenCode 仍可使用它自己的 MCP、RAG、联网和容器策略，平台没有再注入这些策略。

## 限制

远程主机没有可用的 Node/pnpm 依赖，因此没有在远程工作树执行 deepseek-harness 的 TypeScript 测试。当前证据证明了真实 OpenCode 并发原生写入和任务工作树隔离，未把它表述为完整的客户端点击验收或专家 UI 审批。完整交付仍需走现有工作区服务的检查、专家裁决和外部 CI 门禁。
