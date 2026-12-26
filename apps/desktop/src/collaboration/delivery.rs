use super::*;
use crate::git::{common, git, is_sha, raw};
use ed25519_dalek::{pkcs8::DecodePublicKey, Signature, VerifyingKey};
pub fn digest(files: &Value) -> String {
    let mut rows = arr(files)
        .iter()
        .map(|v| {
            json!([
                v["path"],
                v["sha256"],
                v["content_sha256"],
                v["size"],
                v["mode"]
            ])
        })
        .collect::<Vec<_>>();
    rows.sort_by(|a, b| s(&a[0]).cmp(s(&b[0])));
    sha(json!(rows).to_string())
}
pub fn message(m: &Value, g: &Value) -> Vec<u8> {
    let mut repos = vec![];
    for r in arr(&m["repositories"]) {
        repos.push(json!([
            rid(r),
            r["repository_id"],
            r["branch_name"],
            r["rel_path"],
            r["base_commit_sha"],
            digest(&r["files"])
        ]))
    }
    repos.sort_by(|a, b| s(&a[0]).cmp(s(&b[0])));
    json!([
        "delivery",
        g["purpose"],
        g["binding_id"],
        g["expires"],
        g["version"],
        m["task_id"],
        m["snapshot_id"],
        m["source"],
        m["session_generation"],
        m["session_revision"],
        m["workspace_revision"],
        m["repository_set_digest"],
        repos,
        g["projections"]
    ])
    .to_string()
    .into_bytes()
}
pub fn authorize(b: &Value, m: &Value, g: &Value, purpose: &str) -> Result<()> {
    let now = chrono::Utc::now().timestamp_millis();
    ensure!(
        !s(&b["delivery_key"]).is_empty()
            && g["binding_id"] == b["binding_id"]
            && g["purpose"] == purpose
            && g["expires"]
                .as_i64()
                .is_some_and(|x| x > now && x <= now + 60000)
            && g["projections"].is_array(),
        "COLLABORATION_PERMIT_REQUIRED"
    );
    let check = || -> Result<()> {
        let key = VerifyingKey::from_public_key_der(&B64.decode(s(&b["delivery_key"]))?)?;
        let sig = Signature::from_slice(&B64.decode(s(&g["signature"]))?)?;
        key.verify_strict(&message(m, g), &sig)?;
        Ok(())
    };
    check().context("COLLABORATION_INVALID_PERMIT")
}
fn prove(root: &Path, target: &str, tree: &str, patch: &[u8]) -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let index = tmp.path().join("index");
    let index = index.to_string_lossy();
    let env = [("GIT_INDEX_FILE", index.as_ref())];
    raw(root, &["read-tree", target], &env, None)?;
    raw(
        root,
        &["apply", "--cached", "--whitespace=nowarn", "-"],
        &env,
        Some(patch),
    )?;
    ensure!(
        String::from_utf8(raw(root, &["write-tree"], &env, None)?)?.trim() == tree,
        "独立补丁与验收版本不一致"
    );
    let modes = raw(
        root,
        &["diff", "--cached", "--raw", "--no-renames", target],
        &env,
        None,
    )?;
    ensure!(
        !String::from_utf8_lossy(&modes)
            .lines()
            .any(|v| matches!(v.split_whitespace().nth(1), Some("120000" | "160000"))),
        "交付包含链接或子模块，请人工核查"
    );
    Ok(())
}
fn verify_files(dir: &Path, tree: &str, initial: bool) -> Result<()> {
    let index = git(
        dir,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
    )?;
    let expected = format!("{index}.delivery-{tree}");
    if initial {
        fs::File::create_new(&expected)?.write_all(&fs::read(&index)?)?
    }
    let env = [("GIT_INDEX_FILE", expected.as_str())];
    ensure!(
        Path::new(&expected).is_file()
            && String::from_utf8(raw(dir, &["write-tree"], &env, None)?)?.trim() == tree
            && raw(dir, &["diff", "--name-only"], &env, None)?.is_empty()
            && raw(
                dir,
                &["ls-files", "--others", "--exclude-standard"],
                &env,
                None
            )?
            .is_empty(),
        "交付目录有本机改动，请核对后再提交 PR"
    );
    Ok(())
}
fn verify_folder(dir: &Path, b: &str, tip: &str, tree: &str) -> Result<()> {
    absolute(dir)?;
    ensure!(
        dir.is_dir()
            && git(dir, &["symbolic-ref", "--short", "HEAD"])? == b
            && git(dir, &["rev-parse", "HEAD"])? == tip
            && git(dir, &["diff", "--cached", "--name-only"])?.is_empty(),
        "交付分支、暂存区或目录已改变"
    );
    verify_files(dir, tree, false)
}
fn remote(r: &Value, tip: &str) -> Result<String> {
    let name = format!("refs/heads/{}", s(&r["branch_name"]));
    let cwd = path(r);
    git(cwd, &["check-ref-format", &name])?;
    ensure!(
        git(
            cwd,
            &["ls-remote", "--refs", "--exit-code", "--", url(r), &name]
        )?
        .split_whitespace()
        .next()
            == Some(tip),
        "目标分支已更新，请等待重新核验"
    );
    Ok(name)
}
fn clean(cwd: &Path) -> Result<bool> {
    Ok(git(
        cwd,
        &[
            "--no-optional-locks",
            "status",
            "--porcelain=v1",
            "--untracked-files=normal",
        ],
    )?
    .is_empty())
}
pub fn stage(b: &Value, m: &Value, g: &Value, local: Value) -> Result<Value> {
    let mut entries = json!({});
    for projection in arr(&g["projections"]) {
        let (key, tip, tree) = (s(&projection[0]), s(&projection[1]), s(&projection[2]));
        let r = repo(b, key);
        ensure!(
            r.is_object() && is_sha(tip) && is_sha(tree),
            "交付仓库或版本已改变"
        );
        let cwd = path(r);
        let patch = B64.decode(s(&projection[3]))?;
        ensure!(
            !patch.is_empty()
                && !url(r).is_empty()
                && common(cwd)? == Path::new(s(&r["common_git_dir"])),
            "本机仓库与交付版本不匹配"
        );
        let reference = remote(r, tip)?;
        if tip == r["base_commit_sha"] && git(cwd, &["rev-parse", "HEAD"])? == tip && clean(cwd)? {
            prove(cwd, tip, tree, &patch)?;
            continue;
        }
        git(
            cwd,
            &[
                "fetch",
                "--no-tags",
                "--no-write-fetch-head",
                "--",
                url(r),
                &reference,
            ],
        )?;
        git(
            cwd,
            &["merge-base", "--is-ancestor", s(&r["base_commit_sha"]), tip],
        )?;
        prove(cwd, tip, tree, &patch)?;
        let code = sha(json!([b["task_id"], key, tip, tree]).to_string());
        let code = &code[..16];
        let branch = format!("pr/{code}");
        let folder = absolute(&cwd.with_file_name(format!(
            "{}-pr-{code}",
            cwd.file_name().unwrap_or_default().to_string_lossy()
        )))?;
        let previous = b["stagedDelivery"]["entries"]
            .get(key)
            .unwrap_or(&b["deliveries"][key]);
        if previous["path"] == json!(folder)
            && previous["tree"] == tree
            && previous["target"] == tip
        {
            verify_folder(&folder, &branch, tip, tree)?
        } else {
            ensure!(
                !folder.exists(),
                "交付目录已有内容，请保留本机改动并核对分支"
            );
            git(
                cwd,
                &[
                    "-c",
                    if cfg!(windows) {
                        "core.hooksPath=NUL"
                    } else {
                        "core.hooksPath=/dev/null"
                    },
                    "worktree",
                    "add",
                    "-b",
                    &branch,
                    &folder.to_string_lossy(),
                    tip,
                ],
            )?;
            raw(
                &folder,
                &["apply", "--index", "--whitespace=nowarn", "-"],
                &[],
                Some(&patch),
            )?;
            ensure!(
                git(&folder, &["write-tree"])? == tree
                    && git(&folder, &["rev-parse", "HEAD"])? == tip,
                "交付内容发生变化"
            );
            verify_files(&folder, tree, true)?;
            git(&folder, &["read-tree", tip])?;
        }
        entries[key] = json!({"target":tip,"tree":tree,"path":folder,"branch":branch,"snapshot":m["snapshot_id"]});
    }
    Ok(
        json!({"local":local,"version":g["version"],"snapshot":m["snapshot_id"],"binding":g["binding_id"],"proof":sha(g["projections"].to_string()),"entries":entries}),
    )
}
pub fn verify(b: &Value, m: &Value, g: &Value) -> Result<Option<Value>> {
    authorize(b, m, g, "apply")?;
    let stage = &b["stagedDelivery"];
    if arr(&g["projections"]).is_empty() && stage["snapshot"] != m["snapshot_id"] {
        return Ok(None);
    }
    ensure!(
        stage.is_object()
            && stage["snapshot"] == m["snapshot_id"]
            && stage["binding"] == g["binding_id"]
            && stage["version"] == g["version"]
            && stage["proof"] == sha(g["projections"].to_string()),
        "交付版本已变化，请重新核验"
    );
    for row in arr(&g["projections"]) {
        let key = s(&row[0]);
        let tip = s(&row[1]);
        let r = repo(b, key);
        let entry = &stage["entries"][key];
        let cwd = path(r);
        if entry.is_object() {
            verify_folder(
                Path::new(s(&entry["path"])),
                s(&entry["branch"]),
                tip,
                s(&row[2]),
            )?
        } else {
            ensure!(
                git(cwd, &["rev-parse", "HEAD"])? == tip && clean(cwd)?,
                "准备交付后本机代码发生变化"
            )
        }
        remote(r, tip)?;
    }
    authorize(b, m, g, "apply")?;
    Ok(Some(stage.clone()))
}
