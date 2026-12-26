# Tolfane 桌面客户端

Tauri 2 负责窗口、文件与系统调用、本地资源服务、离线语音和本地协同。界面来自 [Vue 应用](../web/README.md)，系统 WebView 加载 `apps/web/dist`。Rust 共享库位于 [workspace-core](../../crates/workspace-core)。部署客户端无需启动本机业务 API 或执行节点。

以下命令在仓库根目录执行。

```powershell
npm ci
npm run dev:desktop
cargo test --locked -p workspace-desktop
npm run build:desktop -- --bundles nsis
./apps/desktop/scripts/verify-installer.ps1
```

安装包输出到 `apps/desktop/release/tauri`。Windows 构建需要稳定版 Rust MSVC、Visual Studio C++ Build Tools、WebView2 与完整 7-Zip。离线语音资源默认放在 `apps/desktop/offline-speech`，只在离线构建且显式启用资源打包时加入安装包。详见[语音构建和验证](../web/README.md)。

验收时在客户端配置测试环境地址并登录。选择工作区，检查仓库映射与 Git 分支。创建服务器任务确认并行开发状态，在本地协同中查看接收预览，核对 IDE 实际变更，再验证冲突恢复和退出后的状态恢复。
