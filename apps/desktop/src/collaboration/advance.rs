//! Prepare detached indexes. Never reset a user's working tree or replay a
//! commit on their behalf. Git's index lock and compare-and-swap on the
//! task ref fence the short installation phase.
use super::gix_ops;
use super::*;
use crate::git::{git, raw};
use projection::{head, hooks};

fn tree(root: &Path, idx: &Path) -> Result<String> {
    let v = raw(
        root,
        &["write-tree"],
        &[("GIT_INDEX_FILE", &idx.to_string_lossy())],
        None,
    )?;
    Ok(std::str::from_utf8(&v)?.trim().to_owned())
}
fn reindex(root: &Path, idx: &Path, from: &str, to: &str, output: &Path) -> Result<()> {
    let patch = raw(
        root,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--cached",
            "--no-renames",
            "--binary",
            "--full-index",
            from,
            "--",
        ],
        &[("GIT_INDEX_FILE", &idx.to_string_lossy())],
        None,
    )?;
    let name = output.to_string_lossy();
    let env = [("GIT_INDEX_FILE", name.as_ref())];
    raw(root, &["read-tree", to], &env, None)?;
    if !patch.is_empty() {
        raw(
            root,
            &["apply", "--cached", "--3way", "--whitespace=nowarn", "-"],
            &env,
            Some(&patch),
        )
        .context("暂存片段与新基线重叠，请在原 IDE 核对暂存内容后重试")?;
    }
    Ok(())
}
fn index(r: &Value) -> Result<PathBuf> {
    let dir = Path::new(s(&r["git_dir"]));
    let file = absolute(&dir.join("index"))?;
    ensure!(
        file == absolute(Path::new(s(&r["git_index_path"])))?,
        "索引位置发生了变化"
    );
    Ok(file)
}
pub fn prepare(r: &Value, target: &str, owner: &str, dir: &Path) -> Result<Value> {
    let current = scan::verified_head(r)?;
    let root = path(r);
    projection::available(Path::new(s(&r["git_dir"])))?;
    let bytes = fs::read(index(r)?)?;
    let mut info = json!({"from":head(r),"target":target,"generation":r["generation"],"index":sha(&bytes),"branch":r["task_branch"]});
    info["actual"] = json!(current);
    if current != head(r) {
        ensure!(
            target == head(r) && r["owner_tree"] == owner,
            "本机有已提交的改动，请在原 IDE 整合最新基线。客户端不会重写提交"
        );
    }
    if target == head(r) {
        // A non-advancing delivery still fences Git during file writes. Give
        // its lock a unique body so recovery cannot remove an IDE's empty lock.
        info["marker"] = json!(id());
        return Ok(info);
    }
    ensure!(
        r["generation"].is_string() && s(&r["task_branch"]).starts_with("task/"),
        "非本任务创建的分支，请在 IDE 手动更新"
    );
    // gix ancestry traversal and config lookup replace `git merge-base` and
    // `git for-each-ref`; only the network `ls-remote` publication probe
    // remains on the native authentication-capable Git path.
    ensure!(
        gix_ops::is_ancestor(root, head(r), target)
            .context("目标历史已改写，当前工作目录保持不变")?,
        "目标历史已改写，当前工作目录保持不变"
    );
    let branch = format!("refs/heads/{}", s(&r["task_branch"]));
    ensure!(
        gix_ops::branch_upstream(root, s(&r["task_branch"]))?.is_none()
            && git(root, &["ls-remote", "--refs", "--", url(r), &branch])?.is_empty(),
        "任务分支已推送，请在原 IDE 合并最新基线"
    );
    scan::tracked(root, true)?;
    let journal = dir.join("advances").join(id());
    fs::create_dir_all(&journal)?;
    let old = journal.join("before");
    let new = journal.join("after");
    let check = journal.join("check");
    atomic(&old, &bytes)?;
    let before = tree(root, &old)?;
    reindex(root, &old, head(r), target, &new)?;
    reindex(root, &new, target, head(r), &check)?;
    ensure!(
        tree(root, &check)? == before,
        "不能无损保留暂存内容，请在原 IDE 中核对"
    );
    info["staged_tree"] = json!(tree(root, &new)?);
    info["next_index"] = json!(sha(fs::read(&new)?));
    info["journal"] = json!(journal);
    save(journal.join("plan.json"), &info)?;
    Ok(info)
}
pub struct Lock {
    file: PathBuf,
    digest: String,
}
impl Drop for Lock {
    fn drop(&mut self) {
        if fs::read(&self.file).is_ok_and(|v| sha(v) == self.digest) {
            let _ = fs::remove_file(&self.file);
        }
    }
}
fn journal(dir: &Path, plan: &Value) -> Result<PathBuf> {
    inside(s(&plan["journal"]), &[dir.join("advances")])
}
pub fn lock(r: &Value, plan: &Value, dir: &Path) -> Result<Lock> {
    ensure!(
        scan::verified_head(r)? == plan["actual"]
            && plan["generation"] == r["generation"]
            && plan["branch"] == r["task_branch"]
            && head(r) == plan["from"],
        "任务目录已变更"
    );
    let idx = index(r)?;
    projection::available(idx.parent().unwrap())?;
    let file = idx.with_extension("lock");
    let mut f = fs::File::create_new(&file).context("Git 正在操作，稍后重试")?;
    let mut lock = Lock {
        file,
        digest: sha([]),
    };
    let original = fs::read(&idx)?;
    ensure!(
        sha(&original) == plan["index"],
        "暂存区在核对后发生了变化，请重新接收"
    );
    if plan["from"] != plan["target"] {
        let buf = fs::read(journal(dir, plan)?.join("after"))?;
        lock.digest = sha(&buf);
        ensure!(lock.digest == plan["next_index"], "候选索引已变化");
        f.write_all(&buf)?;
    } else {
        let marker = plan["marker"].as_str().context("缺少目录写入标识")?;
        lock.digest = sha(marker);
        f.write_all(marker.as_bytes())?;
    }
    f.sync_all()?;
    Ok(lock)
}

pub fn install(r: &mut Value, plan: &Value, lock: &Lock) -> Result<()> {
    let idx = index(r)?;
    ensure!(
        scan::verified_head(r)? == plan["actual"]
            && sha(fs::read(&idx)?) == plan["index"]
            && sha(fs::read(&lock.file)?) == lock.digest,
        "暂存区已变化"
    );
    if plan["from"] != plan["target"] {
        let reference = format!("refs/heads/{}", s(&plan["branch"]));
        git(
            path(r),
            &[
                "-c",
                hooks(),
                "update-ref",
                "-m",
                "Advance task baseline",
                &reference,
                s(&plan["target"]),
                s(&plan["from"]),
            ],
        )?;
        fs::rename(&lock.file, &idx)?;
        ensure!(sha(fs::read(idx)?) == plan["next_index"], "暂存区核对失败");
        r["installed_head"] = plan["target"].clone();
        scan::identity(r)?;
    }
    Ok(())
}

impl Collaboration {
    pub(super) fn recover_advance(&self, b: &mut Value) -> Result<()> {
        if !b["installing"].is_object() {
            return Ok(());
        }
        let plans = b["installing"].clone();
        let mut installed = vec![];
        for r in b["repositories"].as_array_mut().unwrap() {
            let key = rid(r).to_owned();
            let plan = &plans[&key]["plan"];
            if !plan.is_object() {
                continue;
            }
            let root = path(r);
            let info = gix_ops::repo_identity(root)?;
            let branch = info
                .head_branch()
                .context("任务分支发生变化，请核对备份")?
                .to_owned();
            let tip = info.head_oid;
            ensure!(
                branch == plan["branch"]
                    && r["generation"] == plan["generation"]
                    && (tip == plan["actual"] || tip == plan["target"]),
                "任务分支发生变化，请核对备份"
            );
            let idx = index(r)?;
            let digest = sha(fs::read(&idx)?);
            let file = idx.with_extension("lock");
            if plan["from"] == plan["target"] {
                ensure!(tip == plan["actual"], "本机提交已变化，请核对备份");
                if file.try_exists()? {
                    let marker = plan["marker"].as_str().context("缺少目录写入标识")?;
                    ensure!(
                        fs::read(&file)? == marker.as_bytes(),
                        "Git 正在操作，请稍后重试"
                    );
                    fs::remove_file(&file)?;
                }
            } else if tip == plan["target"] {
                if digest == plan["index"] && digest != plan["next_index"] {
                    if !file.try_exists()? {
                        let buf = fs::read(journal(&self.dir, plan)?.join("after"))?;
                        ensure!(sha(&buf) == plan["next_index"], "候选索引已变化");
                        let mut f = fs::File::create_new(&file)?;
                        f.write_all(&buf)?;
                        f.sync_all()?;
                    }
                    ensure!(
                        sha(fs::read(&file)?) == plan["next_index"]
                            && sha(fs::read(&idx)?) == plan["index"]
                            && gix_ops::head_oid(root)? == tip,
                        "中断后暂存区或分支已变化，请核对备份"
                    );
                    fs::rename(&file, &idx)?;
                }
                ensure!(
                    sha(fs::read(&idx)?) == plan["next_index"],
                    "中断后暂存区已变化，请核对备份"
                );
                r["owner_tree"] = plans[&key]["tree"].clone();
                r["installed_head"] = json!(tip);
                installed.push(key);
            } else if file.is_file() && sha(fs::read(&file)?) == plan["next_index"] {
                fs::remove_file(&file)?;
            }
            scan::identity(r)?;
        }
        for key in installed {
            b["deliveries"][&key] = plans[&key].clone();
        }
        b["installing"] = Value::Null;
        b["errors"] = json!(["上次目录更新中断，请核对文件并重新接收"]);
        self.persist(b)
    }
}

pub fn staging(r: &Value, entry: &Value, tip: &str) -> Result<&'static str> {
    let root = path(r);
    // Compare the index against HEAD's tree and the delivered owner tree in
    // process instead of spawning `git diff --cached` on every status call.
    if gix_ops::index_matches_head(root)? {
        if r["owner_tree"].is_string() && tip != head(r) {
            return Ok("committed");
        }
        return Ok("unstaged");
    }
    if entry["tree"].is_string() && gix_ops::index_matches_tree(root, s(&entry["tree"]))? {
        return Ok("exact");
    }
    Ok("partial")
}
