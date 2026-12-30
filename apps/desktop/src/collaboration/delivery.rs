use super::*;
use crate::git::{common, git, is_sha, raw};
use ed25519_dalek::{pkcs8::DecodePublicKey, Signature, VerifyingKey};
pub fn digest(files: &Value) -> String {
    let mut rows = arr(files)
        .iter()
        .map(|v| {
            [
                &v["path"],
                &v["sha256"],
                &v["content_sha256"],
                &v["size"],
                &v["mode"],
            ]
        })
        .collect::<Vec<_>>();
    rows.sort_by(|a, b| s(a[0]).cmp(s(b[0])));
    // Same canonical JSON as the server. Borrow cells instead of allocating
    // a second inventory for each signature verification.
    sha(serde_json::to_vec(&rows).expect("JSON value rows are serializable"))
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
    let _span = metrics::phase("authorize");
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
    let _span = metrics::phase("prove");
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
fn remote(r: &Value, tip: &str) -> Result<String> {
    let _span = metrics::phase("remote");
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
// A moving target may fetch and create an advance journal. Keep that
// path serialized. For a stable baseline proof uses a private Git index.
fn preflight(b: &Value, g: &Value, dir: &Path) -> Result<Value> {
    let _span = metrics::phase("preflight");
    let mut plans = json!({});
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
        if tip == projection::head(r) {
            metrics::parallel(|| remote(r, tip), || prove(cwd, tip, tree, &patch))?;
        } else {
            let reference = remote(r, tip)?;
            git(
                cwd,
                &[
                    "-c",
                    projection::hooks(),
                    "fetch",
                    "--no-tags",
                    "--no-write-fetch-head",
                    "--",
                    url(r),
                    &reference,
                ],
            )?;
            prove(cwd, tip, tree, &patch)?;
        }
        let plan = advance::prepare(r, tip, tree, dir)?;
        plans[key] = plan;
    }
    Ok(plans)
}

pub fn stage(client: &mut Collaboration, b: &Value, m: &Value, g: &Value) -> Result<Value> {
    let _span = metrics::phase("stage");
    let dir = client.dir.clone();
    let (plans, local) = if !arr(&g["projections"]).is_empty()
        && arr(&g["projections"])
            .iter()
            .all(|row| row[1] == projection::head(repo(b, s(&row[0]))))
    {
        metrics::parallel(|| preflight(b, g, &dir), || client.scan(b, false))?
    } else {
        let local = client.scan(b, false)?;
        (preflight(b, g, &dir)?, local)
    };
    let _span = metrics::phase("overlays");
    let objects = &mut client.objects;
    let mut entries = json!({});
    for projection in arr(&g["projections"]) {
        let (key, tip, tree) = (s(&projection[0]), s(&projection[1]), s(&projection[2]));
        let r = repo(b, key);
        let cwd = path(r);
        let plan = &plans[key];
        // Reuse only our own process's immutable Git projection, never a
        // permit or a plan. Recheck the patch, remote and index on every use.
        let cache_key = sha(serde_json::to_vec(&(
            rid(r),
            cwd,
            &r["generation"],
            &repo(m, key)["base_commit_sha"],
            tip,
            tree,
        ))?);
        if let Some((_, projection)) = client.overlay.as_ref().filter(|(k, _)| k == &cache_key) {
            entries[key] = projection.clone();
            entries[key]["plan"] = plan.clone();
            entries[key]["snapshot"] = m["snapshot_id"].clone();
            metrics::count("n_cached_projections", 1);
            continue;
        }
        // All three views use immutable object ids. Avoid a second diff and
        // blob read when the task still rests on its creation commit.
        let owner = projection::overlay(cwd, tip, tree, objects)?;
        let author_base = &repo(m, key)["base_commit_sha"];
        let files = if author_base == tip {
            owner.clone()
        } else {
            projection::overlay(cwd, s(author_base), tree, objects)?
        };
        let parent = projection::overlay(cwd, tree, tip, objects)?;
        entries[key] = json!({"owner":owner,"parent":parent,"plan":plan,"files":files,"target":tip,"tree":tree,"path":cwd,"branch":r["task_branch"],"generation":r["generation"],"snapshot":m["snapshot_id"]});
        if files.as_object().is_some_and(|m| m.len() <= 4096) {
            let mut cache = entries[key].clone();
            cache.as_object_mut().unwrap().remove("plan");
            client.overlay = Some((cache_key, cache));
        }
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
        ensure!(
            entry["target"] == tip
                && entry["tree"] == row[2]
                && entry["generation"] == r["generation"]
                && entry["path"] == r["local_worktree_path"],
            "交付目录或版本发生变化"
        );
        metrics::parallel(|| remote(r, tip), || scan::identity(r))?;
    }
    authorize(b, m, g, "apply")?;
    Ok(Some(stage.clone()))
}
