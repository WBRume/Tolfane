# 工作树引擎实验

先读 [验证报告](REPORT.md)。这是两个隔离的 Cargo 工程，未加入产品的 Cargo workspace。业务后端、远端安装、桌面发布构建都不依赖它们。所有命令只允许在专用测试副本运行。不要在有人编辑的仓库中运行压测或导入任意来源的补丁。

## 只核对结果

在本目录运行 `python verify.py`。只使用 Python 标准库，读取 [evidence](evidence) 下的脱敏测量记录。脚本检查两个 Windows 系列、成对 XFS 结果、三方候选摘要、冲突结果以及基线复核。原始业务文件和客户端账户截图不进仓库。

## Windows 重新测量

使用带 Rust MSVC 工具链的 Windows、NTFS、Git、Python 3.11+、psutil 和 pywin32。脚本按实验机固定到 0、2、4、6 逻辑核，缺少这些核的机器不能复现相同负载。保留至少 15 GiB 临时空间。以下命令从本目录执行，先让 `LAB_REPO` 指向包含测试对象的本机源仓库。要求目标 bench 是全新专用目录。

```powershell
$ErrorActionPreference = 'Stop'
$sha = '03f58a161d3cd92b21ef6e94d07ab741aeb1473f'
$bench = (New-Item -ItemType Directory -Path ../../output/bench).FullName
git clone --no-checkout --no-hardlinks -- $env:LAB_REPO "$bench/source"
git -C "$bench/source" config core.autocrlf true
git -C "$bench/source" config core.symlinks false
git -C "$bench/source" config core.longpaths true
git -C "$bench/source" remote set-url origin https://example.invalid/api.git
cargo build --locked --release -j 2
$seed = & ./target/release/workspace-engine-lab.exe git $bench origin $sha seed | ConvertFrom-Json
if ($LASTEXITCODE -ne 0 -or $seed.files -ne 25210) { throw 'seed failed' }
python ntfs.py $bench t1 $seed.tree_sha256
python ntfs.py $bench p3 $seed.tree_sha256 3
python safety.py
```

`ntfs.py` 有真实 CPU 和 I/O 负载，等待前一项完全退出后再启动下一项。prefix 对应全新目录和记录，不覆盖原有结果。Gitoxide 分支被其他进程占用、工作树已有文件、摘要或索引不一致时都应停止。已领取的目录不会复用。仅清理确认无人使用且完全匹配的测试树，使用普通 `git worktree remove`，不强制删除。

### 让桌面端原有核验读取实验结果

在仓库根目录对两个全新副本单独运行。这个测试会在指定的实验副本创建任务专属分支。测试夹具只授权实验目录的公共 Git 库和当前工作树，使用本地测试地址，不启动服务。

```powershell
$env:LAB_SHA = '03f58a161d3cd92b21ef6e94d07ab741aeb1473f'
$env:CARGO_PROFILE_TEST_DEBUG = '0'
foreach ($slot in 't10a','t11b') {
    $env:LAB_SLOT = (Resolve-Path "output/bench/slot-$slot").Path
    cargo test --locked -p workspace-desktop -j 2 external_engine_uses_production_checks -- --ignored --nocapture
}
cargo test --locked -p workspace-desktop -j 2 collaboration:: -- --test-threads=2
```

### XFS 运行

在本目录的 `versions` 子目录构建，目标平台 x86_64 Linux。Windows 交叉构建时安装 `x86_64-unknown-linux-musl` 目标并设置 `CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld`。使用 `cargo build --release --locked --target x86_64-unknown-linux-musl`。将 `version-lab`、`seed-xfs.sh`、`xfs.py`、`trio.py` 放入 XFS 新建的 0700 目录。使用具有测试仓库只读权限的普通用户。需要 GNU time、GNU cp、Git 和 Python 3.11+。

在独立测试分支给三个真实任务分配报告里的三个需求，结束后只读取各自的工作树。原始基线和改动必须与测试条件一致。下面四个变量依次指向裸仓及三份完成写入的独立仓库目录。每个任务均只改一个指定文件。为避免从真实仓库引入额外内容，先审阅候选差异。

```bash
bash seed-xfs.sh "$BARE" "$REPO_A" "$REPO_B" "$REPO_C"
nice -n 10 python3 xfs.py > xfs.jsonl
PACK_TRIAL=1 nice -n 10 python3 xfs.py > pack.jsonl
nice -n 10 python3 trio.py > trio.jsonl
nice -n 10 python3 checkpoints.py > checkpoints.jsonl
PIN=$(sha256sum inventory | cut -d' ' -f1) ./version-lab proof 0 0
```

实测过程中第 0 轮串行核验，后续改成分区读取，单包和三路实验随后加入。当前脚本用 XFS_READERS 复现读并发数，早期版本逐项读取的内部遍历顺序有所不同。用命令行判断成功时检查退出码与输出行数 32、9、8、101。最后一项逐次物化第 0 轮的 100 份逻辑版本，只在改动文件和对应版本对象完全匹配时记录，每轮都删除当前副本。临时 view 仅用于该次生成和校验，每次试验完成后删除。错误输出不可继续发布。

将已审阅的 `inputs` 放入 Windows 实验根目录 `output/bench/inputs`，在本目录运行 `python replay.py ../../output/bench`。脚本使用临时 Git 索引，不改变实际分支。它会用 Node 24 执行候选 TypeScript 的行为检查，输入必须来自本次可信测试仓库。离线回放没有任何审批准入能力。
