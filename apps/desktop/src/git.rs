use crate::common::*;
use crate::process::{capture, program};
use std::process::Output;

fn git_subcmd(args: &[&str]) -> &'static str {
    let mut skip_value = false;
    for &arg in args {
        if skip_value {
            skip_value = false;
            continue;
        }
        if matches!(
            arg,
            "-c" | "-C" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env"
        ) {
            skip_value = true;
            continue;
        }
        if arg.starts_with('-') {
            continue;
        }
        return match arg {
            "status" => "status",
            "ls-files" => "ls-files",
            "ls-tree" => "ls-tree",
            "rev-parse" => "rev-parse",
            "ls-remote" => "ls-remote",
            "cat-file" => "cat-file",
            "diff" => "diff",
            "fetch" => "fetch",
            "apply" => "apply",
            "worktree" => "worktree",
            "hash-object" => "hash-object",
            "check-attr" => "check-attr",
            _ => "other",
        };
    }
    "other"
}
fn metric_key(subcmd: &str) -> &'static str {
    match subcmd {
        "status" => "n_git_status",
        "ls-files" => "n_git_ls-files",
        "ls-tree" => "n_git_ls-tree",
        "rev-parse" => "n_git_rev-parse",
        "ls-remote" => "n_git_ls-remote",
        "cat-file" => "n_git_cat-file",
        "diff" => "n_git_diff",
        "fetch" => "n_git_fetch",
        "apply" => "n_git_apply",
        "worktree" => "n_git_worktree",
        "hash-object" => "n_git_hash-object",
        "check-attr" => "n_git_check-attr",
        _ => "n_git_other",
    }
}
pub fn run(
    root: &Path,
    args: &[&str],
    env: &[(&str, &str)],
    input: Option<&[u8]>,
) -> Result<Output> {
    let tracking = crate::collaboration::metrics::counting();
    let started = tracking.then(Instant::now);
    let mut c = program("git");
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_NAMESPACE",
        "GIT_PREFIX",
    ] {
        c.env_remove(key);
    }
    c.current_dir(root)
        .args(["-c", "core.longpaths=true", "-c", "core.quotePath=false"])
        .args(args)
        .env("SSH_ASKPASS", "false")
        .env("SSH_ASKPASS_REQUIRE", "force")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "Never")
        .envs(env.iter().copied());
    let output = capture(&mut c, input, &AtomicBool::new(false), 300);
    if let Some(started) = started {
        let subcmd = git_subcmd(args);
        crate::collaboration::metrics::count("n_git_calls", 1);
        crate::collaboration::metrics::count("git_us", started.elapsed().as_micros() as u64);
        crate::collaboration::metrics::count(
            "n_git_stdout_bytes",
            output.as_ref().map_or(0, |o| o.stdout.len() as u64),
        );
        crate::collaboration::metrics::count(metric_key(subcmd), 1);
    }
    output
}
pub fn raw(
    root: &Path,
    args: &[&str],
    env: &[(&str, &str)],
    input: Option<&[u8]>,
) -> Result<Vec<u8>> {
    let o = run(root, args, env, input)?;
    ensure!(
        o.status.success(),
        "{}",
        String::from_utf8_lossy(&o.stderr).trim()
    );
    Ok(o.stdout)
}
pub fn git(root: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8_lossy(&raw(root, args, &[], None)?)
        .trim()
        .to_owned())
}
pub fn remotes(root: &Path) -> Result<Vec<(String, String)>> {
    let mut v = vec![];
    for name in git(root, &["remote"])?.lines() {
        for url in git(root, &["remote", "get-url", "--all", name])?.lines() {
            v.push((name.into(), url.into()))
        }
    }
    Ok(v)
}
pub fn remote(url: &str) -> Result<String> {
    let url = url.trim().trim_end_matches('/');
    if !url.contains("://") {
        if let Some((_, hostpath)) = url.split_once('@') {
            if let Some((host, path)) = hostpath.split_once(':') {
                ensure!(!host.contains('/'), "INVALID_GIT_URL");
                return Ok(format!(
                    "{}/{}",
                    host.to_lowercase(),
                    path.trim_end_matches(".git")
                ));
            }
        }
    }
    let u = reqwest::Url::parse(url).context("INVALID_GIT_URL")?;
    ensure!(
        matches!(u.scheme(), "http" | "https" | "git" | "ssh"),
        "INVALID_GIT_URL"
    );
    let port = match (u.scheme(), u.port()) {
        ("ssh", Some(22)) | ("git", Some(9418)) | (_, None) => String::new(),
        (_, Some(p)) => format!(":{p}"),
    };
    Ok(format!(
        "{}{}/{}",
        u.host_str().context("INVALID_GIT_URL")?.to_lowercase(),
        port,
        u.path().trim_matches('/').trim_end_matches(".git")
    ))
}
pub fn mapping_key(url: &str) -> String {
    remote(url)
        .unwrap_or_else(|_| url.into())
        .to_lowercase()
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .to_owned()
}
pub fn branch(v: &str) -> Result<&str> {
    ensure!(
        !v.is_empty() && !v.starts_with('-') && !v.contains('\0'),
        "INVALID_BRANCH"
    );
    Ok(v)
}
pub fn is_sha(sha: &str) -> bool {
    matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| b.is_ascii_hexdigit())
}
pub fn common(root: &Path) -> Result<PathBuf> {
    Ok(dunce::canonicalize(git(
        root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?)?)
}
pub fn info(root: &Path, sha: &str) -> Result<Value> {
    ensure!(is_sha(sha), "INVALID_SHA");
    let text = git(
        root,
        &[
            "show",
            "--no-patch",
            "--no-show-signature",
            "--format=%H%x00%an%x00%ae%x00%aI%x00%cn%x00%ce%x00%cI%x00%B",
            sha,
            "--",
        ],
    )?;
    let f: Vec<_> = text.splitn(8, '\0').collect();
    ensure!(f.len() == 8 && f[0] == sha, "INVALID_COMMIT");
    Ok(
        json!({"sha":sha,"author_name":f[1],"author_email":f[2],"authored_at":f[3],"committer_name":f[4],"committer_email":f[5],"committed_at":f[6],"message":f[7]}),
    )
}
pub fn inspect(root: &Path, url: &str, roots: &[PathBuf]) -> Result<Value> {
    let mut value = repository_identity(root, url, roots)?;
    let top = Path::new(s(&value["repo_root"]));
    let dirty = !raw(
        top,
        &[
            "-c",
            "core.fsmonitor=false",
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ],
        &[("GIT_OPTIONAL_LOCKS", "0")],
        None,
    )?
    .is_empty();
    value["dirty"] = json!(dirty);
    Ok(value)
}
pub(crate) fn repository_identity(root: &Path, url: &str, roots: &[PathBuf]) -> Result<Value> {
    let text = git(
        &inside(root, roots)?,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-common-dir",
            "--absolute-git-dir",
            "HEAD",
        ],
    )?;
    let f: Vec<_> = text.lines().collect();
    ensure!(f.len() == 4, "INVALID_REPOSITORY");
    let top = inside(f[0], roots)?;
    let common = inside(f[1], roots)?;
    let dir = inside(f[2], roots)?;
    let list = remotes(&top)?;
    let key = remote(url)?;
    let matched = &list
        .iter()
        .find(|(_, url)| remote(url).is_ok_and(|k| k == key))
        .context(
            "REPOSITORY_MISMATCH: 配置地址未匹配任何 fetch remote，请检查个人 fork / upstream",
        )?
        .0;
    ensure!(
        ![
            "MERGE_HEAD",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
            "rebase-merge",
            "rebase-apply",
            "index.lock"
        ]
        .iter()
        .any(|m| dir.join(m).exists()),
        "REPOSITORY_BUSY"
    );
    Ok(
        json!({"repo_root":top,"common_git_dir":common,"matched_remote":matched,"remotes":list.iter().map(|(n,u)|json!({"name":n,"fetch_url":u})).collect::<Vec<_>>(),"head_sha":f[3]}),
    )
}
fn prepare(root: &Path, p: &Value) -> Result<Value> {
    let sha = s(&p["baseSha"]);
    let b = s(&p["branch"]);
    ensure!(
        is_sha(sha)
            && regex::Regex::new(r"^task-patch/[a-zA-Z0-9_-]+/v[0-9]+(?:-[a-zA-Z0-9_.-]+)?$")?
                .is_match(b),
        "Invalid patch identity"
    );
    branch(s(&p["baseBranch"]))?;
    let present = || {
        git(
            root,
            &["rev-parse", "--verify", &format!("{sha}^{{commit}}")],
        )
        .is_ok()
    };
    if !present() {
        let mut list = remotes(root)?;
        list.sort_by_key(|(_, u)| mapping_key(u) != mapping_key(s(&p["remoteUrl"])));
        let mut host = String::new();
        let mut seen = std::collections::HashSet::new();
        for (name, _) in list {
            if seen.insert(name.clone()) {
                if let Err(e) = git(root, &["fetch", "--no-tags", "--", &name]) {
                    if e.to_string().to_lowercase().contains("host key") {
                        host = e.to_string()
                    }
                }
                if present() {
                    break;
                }
            }
        }
        ensure!(present(),"{host} 本地仓库缺少补丁基准 commit {sha}，请同步包含该提交的主仓或 fork 后重试；尚未创建 worktree");
    }
    let parent = child(
        root.parent().context("Invalid root")?,
        ".workspace-patch-worktrees",
    )?;
    let target = child(&parent, &b.replace('/', "-"))?;
    fs::create_dir_all(parent)?;
    git(
        root,
        &["worktree", "add", "-b", b, &target.to_string_lossy(), sha],
    )?;
    Ok(json!({"path":target}))
}
pub fn execute(home: &Path, name: &str, p: &Value) -> Result<Value> {
    let root = absolute(Path::new(s(&p["repoPath"]).trim()))?;
    let r = root.as_path();
    let b = s(&p["branch"]).trim();
    if matches!(
        name,
        "checkout-branch" | "pull-ff-only" | "create-local-branch" | "apply-patch-with-three-way"
    ) {
        guard(&registry(home), r)?
    }
    let args = match name {
        "get-remote-url" => {
            return Ok(json!({"remoteUrl":git(r,&["config","--get","remote.origin.url"])?}))
        }
        "get-head-sha" => return Ok(json!({"headSha":git(r,&["rev-parse","HEAD"])?})),
        "get-remotes" => {
            return Ok(Value::Array(
                remotes(r)?
                    .iter()
                    .map(|(n, u)| json!({"name":n,"fetchUrl":u}))
                    .collect(),
            ))
        }
        "prepare-patch-worktree" => return prepare(r, p),
        "get-status" => {
            let raw =
                String::from_utf8(raw(r, &["status", "--porcelain=v1", "-uall"], &[], None)?)?;
            let mut entries = vec![];
            let mut unmerged = vec![];
            for line in raw.lines().filter(|l| l.len() >= 3) {
                let c = &line[..2];
                let path = line[3..].trim();
                entries.push(json!({"code":c,"path":path}));
                if c.contains('U') || matches!(c, "AA" | "DD") {
                    unmerged.push(path)
                }
            }
            return Ok(
                json!({"isClean":entries.is_empty(),"raw":raw,"entries":entries,"unmergedFiles":unmerged}),
            );
        }
        "validate-repo" => vec!["rev-parse", "--is-inside-work-tree"],
        "fetch-origin" => vec!["fetch", "origin", "--prune"],
        "checkout-branch" => vec!["checkout", branch(b)?],
        "create-local-branch" => vec!["checkout", "-b", branch(b)?],
        "pull-ff-only" => {
            if b.is_empty() {
                vec!["pull", "--ff-only"]
            } else {
                vec!["pull", "--ff-only", "origin", branch(b)?]
            }
        }
        "apply-patch-with-three-way" => {
            ensure!(
                !s(&p["patchText"]).trim().is_empty(),
                "Patch content is required"
            );
            vec!["apply", "--3way", "-"]
        }
        _ => bail!("Unknown git command"),
    };
    let patch = args[0] == "apply";
    let output = run(r, &args, &[], patch.then(|| s(&p["patchText"]).as_bytes()));
    let o = match output {
        Err(e) if name == "validate-repo" => {
            return Ok(json!({"ok":false,"stderr":e.to_string(),"stdout":""}))
        }
        o => o?,
    };
    let stdout = String::from_utf8_lossy(&o.stdout);
    let stderr = String::from_utf8_lossy(&o.stderr);
    let ok = o.status.success() && (name != "validate-repo" || stdout.trim() == "true");
    ensure!(ok || patch || name == "validate-repo", "{stderr}");
    let mut result = json!({"ok":ok,"stdout":stdout,"stderr":stderr});
    if !ok {
        result["exitCode"] = json!(o.status.code())
    }
    if patch {
        result["conflictedFiles"] = if ok {
            json!([])
        } else {
            json!(git(r, &["diff", "--name-only", "--diff-filter=U"])?
                .lines()
                .collect::<Vec<_>>())
        }
    }
    Ok(result)
}
