# Tolfane Web 与桌面端

[项目首页](../../README.md) · [后端启动](../../services/control/README.md) · [Docker 部署](../../deploy/docker/README.md)

Vue 3 页面在浏览器和 Tauri 2 的系统 WebView 里运行。浏览器保留分享、邀请、登录和远端任务。桌面客户端还支持本机 Agent、仓库映射、本地协同、绘图和任务浮窗。

## 开发

在仓库根目录使用 Node.js 22.12+ 安装前端构建工具。Windows 桌面开发还需要 Rust stable、Visual Studio C++ Build Tools 和 WebView2。运行已发布客户端只需系统 WebView。Git 和所选的本机 Agent 由开发者自行安装。

```powershell
npm ci
npm run dev           # Web
npm run dev:desktop     # 桌面端
```

两种启动命令任选其一。开发端口为 `127.0.0.1:5173`。浏览器开发代理通过 `VITE_DEV_API_TARGET` 指定后端，默认连接本机 8000 端口。桌面端在客户端内填写远端服务地址即可使用，无需启动本地业务服务。桌面使用 hash 路由和原生 HTTP，浏览器保留 Web 路由和原有 Docker 镜像构建方式。

## Windows 标签页与窗口

顶部标题栏集成配置中心、工作区切换、标签页和全局搜索。在工作区内点击 `+` 或按 `Ctrl+T`，从气泡菜单选择要打开的页面。按住 `Ctrl` 或用鼠标中键点击侧栏链接也能新开标签。直接拖动标签可排序、拆出和合并。拖动标签栏空白处，或按住一个标签片刻再拖动，可移动整个窗口。

关闭主窗口会退出客户端。重新打开后会按账号和服务器恢复退出时仍打开的窗口、标签顺序、当前页面和窗口位置。显示器变动时，超出屏幕的窗口会移回可用区域。

## 本地协同

适用于 **Agent 在服务器执行的研发任务**：你在本机编辑器中改代码，通过桌面客户端交接修改和接收结果。问题定位任务不提供本地协同。

只看 Agent 结果时，打开“本地协同 → 变更差异”即可查看本轮执行前后的双仓或多仓文件差异，浏览器也可查看，无需映射、下载或开启协同。执行完成通过会话 WebSocket 更新。需要代码时再选择“接收最新代码”，需要交接本地修改时再开启协同。

桌面客户端的 Diff 工具栏提供“打开”入口，行号旁的快捷入口可定位到对应行。在“仓库映射”页配置每个仓库的目录；Diff 工具栏的“打开”组合按钮直接使用上次选择的 IDE，下拉可选择 VS Code、IntelliJ IDEA 或 PyCharm 并打开当前文件。JetBrains 启动路径在同一菜单中配置，各 IDE 的路径和选择保存在当前客户端。VS Code 使用系统 URL Scheme；JetBrains 使用命令行启动程序，Windows 可填写 `idea64.exe` / `pycharm64.exe` 完整路径。跳转打开对应仓库的本地文件，行号按当前 Diff 定位；若本地版本不同，行内容可能不同，文件尚未下载时会提示先接收。实现参数参见 [VS Code 文档](https://code.visualstudio.com/docs/configure/command-line)及 [IntelliJ 文档](https://www.jetbrains.com/help/idea/opening-files-from-command-line.html)。

1. 需要协同时，在任务的“本地协同 → 仓库映射”中，为各个任务仓库选择对应本地目录。首次绑定要求每个仓库的 HEAD 与任务记录的初始提交一致，且没有已暂存、未暂存或未跟踪的修改。
2. 核对仓库与分支后启用。客户端直接使用映射的目录，多个仓库分别记录基线与同步结果。
3. 编辑本地代码后，选择交接本地修改并发送，或主动交接；也可选择纯云端输入，继续使用服务器上的代码。磁盘变化不会自动作为新的 Agent 输入提交。
4. Agent 执行期间仍可编辑本地文件。收到云端结果后查看差异；冲突按文件处理，恢复所选文件前保留备份，不整体重置本地仓库。
5. 离开会话时按提示选择仅接收或挂起；重新进入后可恢复协同。任务收尾使用已确认的云端版本，需要纳入的本地修改应先完成交接。

协同传输会跳过以 `-sync` 或 `-collaboration` 结尾的隐藏目录，以及协同生成的备份和暂存文件。

本地协同与“在本机运行 Agent”是两种使用方式；后者的内网资源配置见[后端说明](../../services/control/README.md#本机-agent-资源)。

## Windows x64 安装包

```powershell
npm run build:desktop -- --bundles nsis
./apps/desktop/scripts/verify-installer.ps1
```

发布目录为 `apps/desktop/release/tauri/Tolfane_<版本>_x64-setup.exe`。安装程序在缺少 WebView2 时下载系统运行库。CI 检查 NSIS 内容与解压完整性，校验脚本需要完整版 7-Zip，支持 `-SevenZip` 指定程序路径。默认未签名。

## 适配边界和检查

- `desktop/api.ts` 和 `src/types/desktop.ts` 维护 Vue 接口。业务组件通过 `getDesktopApi()` 使用 `window.desktopApi`。命令按域命名，例如 `git:get-status`。主窗口和工作区副窗通过 `src/desktop/initialize.ts` 连接 Rust。下载使用二进制 IPC。任务浮窗与绘图窗各有专用权限。
- `apps/desktop/src/` 实现窗口、配置、进程、网络与语音。 `resources/` 提供带令牌鉴权的资源服务，使用 `contracts/schemas` 的命令和回执校验。 `collaboration/` 负责仓库检查、文件观察、内容索引、许可验证和按文件恢复。
- 浏览器和桌面分别发送 `X-Client-Platform` 的 `web` 与 `desktop` 值。本机任务仍由服务端校验桌面权限。
- 桌面应用标识为 `com.tolfane.desktop`。客户端在当前配置目录中读取配置、快捷键、窗口布局、本地资源和设备身份。验收时可将 `TOLFANE_DESKTOP_PROFILE` 设为独立的绝对目录，并通过 `WEBVIEW2_USER_DATA_FOLDER` 隔离 WebView2 数据。请勿提交登录凭证和服务令牌。

```powershell
npm run check:file-lines
npm run typecheck
npm test -- --maxWorkers=3 --minWorkers=1
npm run build
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

跨端验收在 `services/control/` 执行 `python -m pytest tests/workspace_collaboration/test_desktop_bridge.py -q`，需要 Python 测试依赖、Git、Rust 和系统构建工具。测试会多次重启 Rust 测试程序，验证签名、交接、冲突恢复和持久化。

桌面验收使用测试账号和专用克隆。连接远端后检查工作区、标签拆分与重启恢复，核对本地仓库 HEAD，执行交接和接收，用同一文件制造冲突并核对备份。退出后检查本地监听端口和受控子进程已经关闭。

## 语音输入：构建时选择 API / 离线 / 关闭

聊天输入框提供录音、停止和取消操作，页面不提供功能开关或模式选择。WebSocket 模式的识别结果实时写入输入框光标处，同一句的中间结果在原位置修订，停止时不会重复追加；HTTP 模式在停止录音、上传转写完成后写入，离线模式在本地推理完成后写入。输入框原有内容保留，不自动发送；取消或断线保留已经写入的文字。录音期间暂停发送，切换会话、离开页面或取消会释放麦克风并丢弃迟到结果。手动修改正在识别的文字时会结束本次语音输入，保留手动修改。每段最多 60 秒。

`SPEECH_BUILD_MODE` 在**前端构建进程的环境变量**中配置，修改后需要重新构建前端及桌面主进程：

| 值 | 浏览器 | Tauri 2 | 附加资源 |
| --- | --- | --- | --- |
| `api`（默认） | 所选语音插件 | 所选语音插件 | 无本地模型或 Sherpa 依赖 |
| `offline` | 不显示录音入口 | Sherpa-ONNX + SenseVoice-Small INT8 | 本地准备资源，可选随包携带 |
| `off` | 不显示录音入口 | 不显示录音入口 | 无 |

```powershell
$env:SPEECH_BUILD_MODE = 'api'  # 也可为 offline / off
$env:SPEECH_BUNDLE_ASSETS = '0'
npm run build                       # Web
npm run build:desktop -- --bundles nsis
```

开发命令同样读取上述环境变量。Docker Web 镜像支持同名 build argument；Compose 使用 `${SPEECH_BUILD_MODE:-api}`。桌面 CI 读取同名仓库变量，默认 API 模式、不附带语音资源。不要将长期 API Key 写进任何 `VITE_*` 或前端构建变量。

### API 模式：供应商插件

默认使用百炼 WebSocket 插件，默认模型为 `qwen-audio-3.1-asr-flash-streaming`。系统配置页可选择插件、识别方式和模型，未覆盖的字段使用后端环境配置：

```dotenv
SPEECH_API_ENABLED=true
SPEECH_PROVIDER=bailian
SPEECH_TRANSPORT=auto
SPEECH_API_MODEL=
SPEECH_API_KEY=<百炼长期 API Key，仅后端持有>
SPEECH_API_REGION=beijing
SPEECH_TOKEN_TTL_SECONDS=120
SPEECH_TOKEN_REQUESTS_PER_MINUTE=6
```

另一个内置插件是 `openai_compatible`，支持录音结束后通过 HTTP 上传。配置完整转写端点和服务端密钥即可使用遵循该接口的供应商：

```dotenv
SPEECH_MODE=api
SPEECH_PROVIDER=openai_compatible
SPEECH_TRANSPORT=http
SPEECH_API_ENDPOINT=https://api.openai.com/v1/audio/transcriptions
SPEECH_API_MODEL=whisper-1
SPEECH_API_KEY=<仅后端持有的供应商密钥>
```

HTTP 模式不预连接 WebSocket；停止录音后，将最长 60 秒的单声道 16 kHz PCM16 WAV 上传至登录保护的 `/api/speech/transcriptions`。后端检查音频、限流并以 multipart 文件调用供应商，统一读取 JSON `text`；前端取消、切换会话或配置变化时中止上传并丢弃过期结果。配置版本不匹配的录音不会发送给新供应商。供应商请求与响应均有超时/大小限制，错误响应不会回传上游内容或密钥。

HTTP 插件的“测试连接”会发送 0.1 秒静音音频，可能产生少量费用。自动能力轮询只读取最近五分钟的实际验证结果，不上传音频；没有验证记录时如实显示尚未确认连通性。接口契约见 [OpenAI 转写接口](https://developers.openai.com/api/reference/resources/audio/subresources/transcriptions/methods/create)。

升级前在 `services/control` 运行 `python -m alembic upgrade head`，为现有向量配置补充协议字段。Embedding 通过 `SEARCH_EMBEDDING_PROTOCOL=openai_compatible` 或系统配置中的“向量接口类型”选择协议；端点和模型继续可配置。CLI 初始化从环境配置读取地址与模型，向量维度从响应确认。旧向量配置默认使用 OpenAI 兼容协议，协议与模型一起参与索引身份判断。

#### 扩展协议与语音插件

- Embedding：在 `services/control/app/domains/search/embedding_protocols.py` 实现 `EmbeddingProtocol` 并加入 `PROTOCOLS`。适配器负责构造请求与解析响应；结果仍应通过公共数量、顺序、维度和有限数值校验。配置页自动展示注册类型。新增协议需要重新构建对应索引，不能修改已绑定索引的向量空间。
- 语音后端：在 `services/control/app/domains/ai/speech/` 实现 `SpeechProvider`，在 `registry.py` 的 `PROVIDERS` 中注册。声明 `transports`、`default_transport`、`config_fields`，实现配置检查、连通性探测以及所支持的 `create_session` / `transcribe`。插件专属字段使用唯一 key，关联的环境默认值在 `app/config.py` 声明；密钥字段使用 `secret`，沿用加密存储与脱敏机制。
- 语音前端：HTTP 插件直接复用后端统一转写入口。WebSocket 插件在 `apps/web/src/utils/speech/provider.ts` 的 `speechStreamProviders` 注册，实现 `SpeechStream`；将供应商中间结果转换为完整当前文本，`finish()` 返回最终文本，`cancel()` 释放全部连接、队列和计时器。按供应商能力声明是否可预连接、是否能复用短期凭据。
- 插件属于受信任的部署代码，注册后随应用构建/启动加载。业务配置不能指定任意模块路径或执行脚本。长期密钥仅供后端使用；直连插件只能向前端签发短期凭证。新增只接受服务端密钥的实时协议时，应由其插件提供后端中继，不能把长期密钥塞入浏览器连接参数。

#### 百炼直连与录音生命周期

登录用户通过 `POST /api/speech/sessions` 领取短期 `st-` 凭证，响应禁止缓存；Redis 按用户限制签发次数，Redis 不可用时返回 503。前端仅将临时凭证保存在本次录音的内存中，通过 `wss://dashscope.aliyuncs.com/api-ws/v1/inference?api_key=<临时凭证>` 直连百炼；音频不经过 Tolfane 后端。新加坡 Key 使用 `SPEECH_API_REGION=singapore`，两个地域的 Key 不能混用。

聊天输入组件可用时自动领取短期凭证、建立 WebSocket 并启动识别任务，不依赖输入框聚焦、鼠标悬停或点击，点击前不访问麦克风。页面保持在前台且输入可用时保持任务待命，每秒发送 100 毫秒合成静音保活，约增加每分钟前台待命 6 秒的上传音频（实际计费以百炼用量为准）。窗口失焦、页面隐藏、输入禁用或组件卸载时释放闲置连接，恢复可用后自动准备；后台失败采用递增退避，遇到签发限流至少等 60 秒重试。短期凭证仅缓存在组件内存，在失效前 15 秒更新，后续录音复用尚有效的凭证，切换服务器时清除；后端复用 HTTP 连接并在应用退出时释放。

点击录音复用待命任务，麦克风设备、AudioContext 和 AudioWorklet 并行初始化，不等待网络；麦克风就绪即提示“请开始说话”，音量条实时反馈采集状态。首次访问仍须允许麦克风权限。每 20 毫秒发送 PCM；连接未完成时音频暂存在最多容纳 20 秒的内存队列，收到 `task-started` 才按顺序发送。停止时先排空队列，再发送 `finish-task`，完成后自动准备下次任务。使用 VAD 断句和 600 毫秒停顿阈值；`result-generated` 的中间/最终句子直接更新输入框，不另设文字预览浮层。设备不支持 16 kHz 时在发送音频前按实际采样率重新建立任务。预连接失败会在点击时重试；录音中连接超时、上游错误或断线则停止录音，不自动重传音频。浏览器麦克风需要 HTTPS 或 localhost。

待命只消除连接准备的等待，不能消除音频上下文、网络传输和服务端识别的耗时。验收须同时记录点击到首字、有声音频发出到上游首个非空结果、收到结果到输入框显示，且直接点击麦克风前不得聚焦输入框或悬停按钮。样例中的开头静音不应被当作模型推理时间。

临时凭证继承长期 Key 的权限；生产建议使用仅授权此 ASR 模型的百炼 Key。临时凭证的 TTL 和签发限流不等同于单次识别计费配额。

协议参考：[模型接入](https://help.aliyun.com/zh/model-studio/qwen-audio-asr-streaming-model-access)、[客户端事件](https://help.aliyun.com/zh/model-studio/qwen-audio-asr-streaming-client-events)、[服务端事件](https://help.aliyun.com/zh/model-studio/qwen-audio-asr-streaming-server-events)、[临时 API Key](https://help.aliyun.com/zh/model-studio/generate-temporary-api-key)。浏览器使用临时 Key 的 query 鉴权已通过实际建连验证。

### 离线模式：可选资源，默认不随包携带

模型限定为 **SenseVoice-Small**。官方 `sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2024-07-17` 中的 `model.int8.onnx` 约 228 MB

桌面端以本机 `sherpa-onnx-offline` 子进程识别，不依赖 Python、Node 原生扩展；识别时无需网络。Windows x64 可显式运行下面的命令准备资源，普通安装/构建不会调用该命令：

```powershell
# 在仓库根目录执行，仅部署者准备离线版时下载一次。
npm run speech:prepare -w @tolfane/desktop
$env:SPEECH_BUILD_MODE = 'offline'
$env:SPEECH_ASSETS_DIR = (Resolve-Path './offline-speech').Path
$env:SPEECH_BUNDLE_ASSETS = '0'  # 外置资源，保持客户端安装包体积
npm run dev:desktop
```

准备脚本固定 Sherpa-ONNX 1.13.8（Windows x64 shared-MT/no-tts）和官方 SenseVoice-Small INT8 2024-07-17 模型，校验下载文件 SHA-256，只保留识别需要的可执行文件、DLL、模型、词表和许可证。**实际识别官方中文样例成功后**才生成最终资源目录及 `manifest.json`。下载失败、校验失败、DLL/模型无法加载都会报错，不留下半成品资源目录。目标目录已存在时不会覆盖；更换版本请指定新的 `SPEECH_ASSETS_DIR`。

下载缓存默认在系统临时目录的 `speech-assets-cache/`，可用 `SPEECH_CACHE_DIR` 指定。断网准备环境可提前复制完整缓存（文件名和 SHA-256 见 `desktop/speech/prepare.ts`），随后运行同一命令。其他平台须准备匹配目标 OS/架构的官方运行库；自动准备及真实推理当前验收平台为 Windows x64。

资源目录布局如下：

```text
offline-speech/
  model.int8.onnx             # SenseVoice-Small INT8
  tokens.txt
  bin/sherpa-onnx-offline.exe  # Linux/macOS 无 .exe 后缀
  bin/*.dll                  # Windows 依赖库；其他平台保留发行包 lib/ 布局
  lib/                       # 如所用平台发行包需要
  licenses/                  # 模型和运行库许可证
  manifest.json              # 准备脚本生成的来源、版本、平台、文件 SHA-256
```

`SPEECH_BUILD_MODE=offline`、`SPEECH_BUNDLE_ASSETS=0` 可在没有资源的构建机上打包。运行时通过环境变量 `SPEECH_ASSETS_DIR` 指定本地目录，或将资源放到应用资源目录下的 `offline-speech/`。缺失资源时录音按钮不可用，并提供缺失提示。

只有显式设置 `SPEECH_BUNDLE_ASSETS=1` 才将 `SPEECH_ASSETS_DIR`（默认 `apps/desktop/offline-speech/`）复制到安装包；仅允许与 `offline` 模式组合，资源或 Windows ONNX DLL 缺失、manifest 标注了不匹配的模型/平台/架构时会终止打包。关闭此选项时不会检测/下载/携带模型，构建机无需安装 Sherpa-ONNX。不要把整个上游开发包、测试音频或其他模型放入打包目录。

离线音频使用 16 kHz 单声道 PCM16 WAV。Rust 校验资源哈希和 WAV 头，创建独立临时目录，限制识别进程运行 120 秒。退出和取消会终止受控进程并回收临时目录。

### 真实离线样例

设置 `SPEECH_TEST_WAV` 为准备脚本使用的官方中文 WAV 的绝对路径，设置 `SPEECH_ASSETS_DIR` 后执行 `cargo test --workspace -- offline_sample_when_supplied`。不设置样例路径时常规测试不启动模型。麦克风权限、实体录音与输入框回填需要另行在客户端验收。
