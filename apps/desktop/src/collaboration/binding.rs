use super::*;
use crate::git::{common, git, inspect, is_sha, raw, repository_identity, run};
pub fn create(r: &Value, p: &Value) -> Result<()> {
    let base = Path::new(s(&r["mapped_repo_root"]));
    let target = path(r);
    let b = s(&r["task_branch"]);
    let commit = s(&r["base_commit_sha"]);
    let file = Path::new(s(&p["state"]))
        .join("initializations")
        .join(s(&p["task_id"]))
        .join(format!("{}.json", rid(r)));
    let mut v = json!({"task_id":p["task_id"],"task_repository_id":rid(r),"target":target,"branch":b,"base_commit_sha":commit,"repo_root":base,"common_git_dir":r["common_git_dir"]});
    let reference = format!("refs/heads/{b}");
    let head = || git(base, &["rev-parse", "--verify", &reference]).ok();
    if file.exists() {
        let old = read(&file)?;
        ensure!(
            v.as_object().unwrap().iter().all(|(k, x)| *x == old[k]),
            "COLLABORATION_INITIALIZATION_IDENTITY_CHANGED"
        );
        v = old
    } else {
        ensure!(
            head().is_none() && !target.exists(),
            "COLLABORATION_WORKTREE_OWNERSHIP_CONFLICT"
        );
        v["marker"] = json!(format!("Workspace initialization {}", id()));
        v["phase"] = json!("PLANNED");
        save(&file, &v)?
    }
    if head().is_none() {
        git(
            base,
            &[
                "update-ref",
                "--create-reflog",
                "-m",
                s(&v["marker"]),
                &reference,
                commit,
                &"0".repeat(commit.len()),
            ],
        )?;
    }
    ensure!(
        head().as_deref() == Some(commit)
            && git(base, &["reflog", "show", "-1", "--format=%gs", &reference])? == v["marker"],
        "COLLABORATION_WORKTREE_OWNERSHIP_CONFLICT"
    );
    if !target.exists() || fs::read_dir(target)?.next().is_none() {
        fs::create_dir_all(target.parent().unwrap())?;
        git(
            base,
            &[
                "-c",
                "core.longpaths=true",
                "worktree",
                "add",
                "--no-checkout",
                &target.to_string_lossy(),
                b,
            ],
        )?;
    }
    scan::identity(r).context("COLLABORATION_WORKTREE_OWNERSHIP_CONFLICT")?;
    v["phase"] = json!("WORKTREE_CREATED");
    save(&file, &v)?;
    if raw(target, &["ls-files", "-z"], &[], None)?.is_empty() {
        git(target, &["read-tree", "HEAD"])?;
    } else {
        git(target, &["diff-index", "--cached", "--quiet", "HEAD", "--"])
            .context("COLLABORATION_INITIALIZATION_HAS_LOCAL_EDITS")?;
    }
    v["phase"] = json!("POPULATING");
    save(&file, &v)?;
    run(
        target,
        &["-c", "core.longpaths=true", "checkout-index", "--all"],
        &[],
        None,
    )?;
    ensure!(
        git(target, &["status", "--porcelain"])?.is_empty(),
        "COLLABORATION_INITIALIZATION_INCOMPLETE_OR_LOCAL_EDITS"
    );
    v["phase"] = json!("READY");
    save(file, &v)
}
pub fn inputs(p: &Value) -> Result<&[Value]> {
    let rows = arr(&p["repositories"]);
    ensure!(
        (1..=100).contains(&rows.len()),
        "COLLABORATION_REPOSITORIES_REQUIRED"
    );
    Ok(rows)
}
fn unique(r: &Value, prior: &[Value]) -> Result<()> {
    identifier(rid(r))?;
    let mount = scan::safe(s(&r["rel_path"]))?.to_lowercase();
    ensure!(
        is_sha(s(&r["base_commit_sha"])),
        "COLLABORATION_BASE_COMMIT_REQUIRED"
    );
    ensure!(
        !prior.iter().any(|v| rid(v) == rid(r)
            || overlaps(
                Path::new(&s(&v["rel_path"]).to_lowercase()),
                Path::new(&mount)
            )),
        "COLLABORATION_REPOSITORY_OVERLAP"
    );
    Ok(())
}
fn binding(p: &Value, root: &Path, repos: Vec<Value>) -> Value {
    let mut b = json!({"task_id":p["task_id"],"binding_id":p["binding_id"],"delivery_key":p["delivery_key"],"task_root":root,"expected_repository_ids":arr(&p["repositories"]).iter().map(rid).collect::<Vec<_>>(),"repositories":repos,"baseline":null,"target":null,"conflicts":[],"conflict_set_id":null,"applied":{},"errors":[],"metadata":{"protocol_version":2,"task_id":p["task_id"],"snapshot_id":"","workspace_revision":p["workspace_revision"].as_u64().unwrap_or(0),"session_generation":p["session_generation"],"session_revision":p["session_revision"],"repository_set_digest":p["repository_set_digest"],"source":"INITIAL"}});
    if p["directory_mode"] == "MAPPED" {
        b["large_manifest"] = json!(p["large_manifest"] == true);
        b["directory_mode"] = json!("MAPPED")
    }
    b
}
fn occupied(owners: &[DirectoryOwner], t: &str, root: &Path) -> bool {
    owners.iter().any(|v| {
        v.task_id != t
            && (!v.released || v.suspended)
            && v.repositories
                .iter()
                .any(|r| overlaps(root, &r.local_worktree_path))
    })
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum MappingMode {
    Plan,
    Inspect,
    Stage,
}

impl Collaboration {
    pub(super) fn dedicate(&self, p: &Value) -> Result<Value> {
        let t = identifier(s(&p["task_id"]))?;
        ensure!(self.load(t)?.is_null(), "任务已有工作目录");
        let r = &inputs(p)?[0];
        unique(r, &[])?;
        let meta = repository_identity(Path::new(s(&r["local_path"])), url(r), &self.roots()?)?;
        let source = Path::new(s(&meta["repo_root"]));
        let root = super::precheckout::Worktree::create(
            source,
            r,
            &sha(json!([t, rid(r)]).to_string())[..12],
        )?
        .publish();
        resources::grant(
            self.dir.parent().unwrap(),
            &[root.to_string_lossy().into_owned()],
            false,
        )?;
        Ok(json!(root))
    }
    pub(super) fn mapping(&mut self, p: &Value, stage: bool) -> Result<Value> {
        self.mapping_in(
            p,
            if stage {
                MappingMode::Stage
            } else {
                MappingMode::Inspect
            },
            &self.roots()?,
        )
    }
    pub(super) fn mapping_in(
        &mut self,
        p: &Value,
        mode: MappingMode,
        roots: &[PathBuf],
    ) -> Result<Value> {
        let t = s(&p["task_id"]);
        let rows = inputs(p)?;
        let mut checks = vec![];
        let mut repos = vec![];
        let mut destinations = vec![];
        for (i, r) in rows.iter().enumerate() {
            let mut c = json!({"task_repository_id":rid(r),"local_path":r["local_path"],"expected_head":r["base_commit_sha"],"changes":[],"errors":[]});
            let mut errors = vec![];
            let check = (|| -> Result<()> {
                unique(r, &rows[..i])?;
                let meta = repository_identity(Path::new(s(&r["local_path"])), url(r), roots)?;
                let root = Path::new(s(&meta["repo_root"]));
                // An incompatible HEAD can only be a source of Git objects.
                // Don't walk an unrelated IDE checkout to decide whether to use it.
                if mode == MappingMode::Plan && meta["head_sha"] != r["base_commit_sha"] {
                    ensure!(
                        !repos.iter().any(|v| overlaps(root, path(v))),
                        "COLLABORATION_REPOSITORY_OVERLAP"
                    );
                    c["local_path"] = json!(root);
                    errors.push("HEAD_MISMATCH".into());
                    repos.push(json!({"local_worktree_path":root}));
                    return Ok(());
                }
                let (detail, status) = metrics::parallel(
                    || {
                        git(
                            root,
                            &[
                                "rev-parse",
                                "--path-format=absolute",
                                "--absolute-git-dir",
                                "--git-path",
                                "index",
                                "--git-path",
                                "objects",
                                "HEAD^{tree}",
                                "--abbrev-ref",
                                "HEAD",
                            ],
                        )
                    },
                    || {
                        let _timer = metrics::phase("mapping_status");
                        Ok(String::from_utf8(raw(
                            root,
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
                        )?)?)
                    },
                )?;
                let v: Vec<_> = detail.lines().collect();
                ensure!(v.len() == 5, "INVALID_REPOSITORY");
                c["local_path"] = json!(root);
                c["local_head"] = meta["head_sha"].clone();
                c["local_branch"] = json!(v[4]);
                c["clean"] = json!(status.is_empty());
                c["changes"] = json!(status.lines().take(30).collect::<Vec<_>>());
                if meta["head_sha"] != r["base_commit_sha"] {
                    errors.push("HEAD_MISMATCH".to_owned())
                }
                if !status.is_empty() {
                    errors.push("WORKTREE_DIRTY".into())
                }
                if repos.iter().any(|v| overlaps(root, path(v))) {
                    errors.push("COLLABORATION_REPOSITORY_OVERLAP".into())
                }
                let mut mapped = r.clone();
                for k in ["local_path", "mapped_repo_root", "local_worktree_path"] {
                    mapped[k] = json!(root)
                }
                mapped["git_dir"] = json!(dunce::canonicalize(v[0])?);
                mapped["git_index_path"] = json!(v[1]);
                mapped["git_objects_path"] = json!(v[2]);
                mapped["git_base_tree"] = json!(v[3]);
                mapped["task_branch"] = json!(v[4]);
                mapped["common_git_dir"] = meta["common_git_dir"].clone();
                mapped["directory_mode"] = json!("MAPPED");
                mapped["files"] = json!([]);
                destinations.push((i, repos.len()));
                repos.push(mapped);
                Ok(())
            })();
            if let Err(e) = check {
                errors.push(e.to_string())
            }
            c["errors"] = json!(errors);
            checks.push(c);
        }
        // Check all actual destinations against one fresh read at the end
        // of mapping. Source-only entries have no claim on their directory.
        if !destinations.is_empty() {
            let owners = self.bindings()?;
            for (check, repo) in destinations {
                if occupied(&owners, t, path(&repos[repo])) {
                    checks[check]["errors"]
                        .as_array_mut()
                        .context("INVALID_MAPPING_CHECK")?
                        .push(json!("DIRECTORY_BUSY"));
                }
            }
        }
        let ready = checks.iter().all(|v| arr(&v["errors"]).is_empty());
        if mode == MappingMode::Stage && ready {
            let start = Instant::now();
            let started_at = chrono::Utc::now().timestamp_millis();
            let mut draft = binding(p, &self.dir.join("mapped-tasks").join(t), repos);
            let manifest = self.index.scan(&draft, &mut self.objects, true, false)?;
            draft["baseline"] = manifest;
            let stats = json!({"started_at":started_at,"elapsed_ms":start.elapsed().as_millis(),"commit_repositories":rows.len(),"scans":self.index.metrics});
            self.cuts
                .insert(t.into(), (p["repositories"].clone(), draft, stats));
        }
        Ok(json!({"ready":ready,"checks":checks}))
    }
    pub(super) fn unoccupied(&self, t: &str, repos: &[Value]) -> Result<()> {
        let owners = self.bindings()?;
        for r in repos {
            ensure!(
                !occupied(&owners, t, path(r)),
                "COLLABORATION_DIRECTORY_IN_USE: {}",
                path(r).display()
            );
        }
        Ok(())
    }
    pub(super) fn prepare(&mut self, p: &Value, mut previous: Value) -> Result<Value> {
        let t = identifier(s(&p["task_id"]))?;
        identifier(s(&p["binding_id"]))?;
        let rows = inputs(p)?;
        let mapped = p["directory_mode"] == "MAPPED";
        let resume = mapped
            && previous["directory_mode"] == "MAPPED"
            && (previous["released"] != true || previous["suspended"] == true)
            && previous["baseline"].is_object()
            && (p["initial_delivery"].is_null()
                || !s(&previous["baseline"]["snapshot_id"]).is_empty())
            && (previous["binding_id"] == p["binding_id"]
                || previous["suspended"] == true
                    && previous["binding_id"] == p["previous_binding_id"]);
        if resume || !mapped && !previous.is_null() {
            ensure!(
                arr(&previous["expected_repository_ids"]).len() == rows.len()
                    && rows
                        .iter()
                        .all(|r| arr(&previous["expected_repository_ids"])
                            .contains(&r["task_repository_id"])),
                "COLLABORATION_REPOSITORY_SET_MISMATCH"
            );
            for old in arr(&previous["repositories"]) {
                let new = repo(p, rid(old));
                ensure!(
                    old["repository_id"] == new["repository_id"]
                        && old["repo_url"] == new["repo_url"]
                        && old["rel_path"] == new["rel_path"]
                        && (!mapped || old["branch_name"] == new["branch_name"])
                        && dunce::canonicalize(s(&new["local_path"]))?
                            == Path::new(s(&old["mapped_repo_root"])),
                    "COLLABORATION_BINDING_CONFLICT"
                )
            }
            if resume {
                self.unoccupied(t, arr(&previous["repositories"]))?;
                previous["large_manifest"] = json!(p["large_manifest"] == true);
                let delta = p["delta_transport"] == true;
                let local = if delta {
                    self.scan_into_context(&previous, false)?;
                    None
                } else {
                    Some(self.scan(&previous, false)?)
                };
                previous["released"] = json!(false);
                previous["suspended"] = json!(false);
                previous["binding_id"] = p["binding_id"].clone();
                if p["delivery_key"].is_string() {
                    previous["delivery_key"] = p["delivery_key"].clone()
                }
                self.persist(&previous)?;
                let result = if delta {
                    self.status_cached(&previous, false, p)?
                } else {
                    self.status_for(&previous, local, false, p)?
                };
                self.store_binding(t, previous);
                return Ok(result);
            }
        }
        if mapped {
            if !self.cuts.get(t).is_some_and(|x| x.0 == p["repositories"]) {
                let result = self.mapping(p, true)?;
                ensure!(
                    result["ready"] == true,
                    "COLLABORATION_MAPPING_CHECK_FAILED: {}",
                    result["checks"]
                )
            }
            let (_, cut, metrics) = self
                .cuts
                .remove(t)
                .context("COLLABORATION_CHECKOUT_REQUIRED")?;
            {
                let _timer = metrics::phase("verify_cut");
                self.index.verify_cut(&cut)?;
            }
            self.unoccupied(t, arr(&cut["repositories"]))?;
            ensure!(
                previous["target"].is_null()
                    && arr(&previous["conflicts"]).is_empty()
                    && previous["applied"].as_object().is_none_or(|x| x.is_empty()),
                "COLLABORATION_DELIVERY_REQUIRED"
            );
            ensure!(
                previous.is_null()
                    || previous["released"] == true
                    || previous["binding_id"] == p["binding_id"]
                    || previous["binding_id"] == p["previous_binding_id"],
                "COLLABORATION_BINDING_CONFLICT"
            );
            let mut b = binding(
                p,
                &self.dir.join("mapped-tasks").join(t),
                arr(&cut["repositories"]).to_vec(),
            );
            b["baseline"] = b["metadata"].clone();
            b["baseline"]["repositories"] = cut["baseline"]["repositories"].clone();
            storage::set_baseline_ref(&mut b)?;
            let mut target = p["initial_delivery"]["target"].clone();
            let mut changed = false;
            if !p["initial_delivery"].is_null() {
                let proofs = arr(&p["initial_delivery"]["checkout"]);
                let base = &b["baseline"];
                ensure!(
                    target["snapshot_id"] == p["snapshot_id"]
                        && !s(&p["snapshot_id"]).is_empty()
                        && target["protocol_version"] == 2
                        && target["source"] == "INITIAL"
                        && base["session_generation"] == target["session_generation"]
                        && base["session_revision"] == target["session_revision"]
                        && proofs.len() == rows.len(),
                    "COLLABORATION_TARGET_IDENTITY_MISMATCH"
                );
                for r in arr(&base["repositories"]) {
                    ensure!(
                        proofs.iter().any(|x| rid(x) == rid(r)
                            && x["base_commit_sha"] == r["base_commit_sha"]
                            && x["files_digest"] == delivery::digest(&r["files"])),
                        "COLLABORATION_CHECKOUT_BASE_MISMATCH"
                    )
                }
                changed = arr(&target["repositories"])
                    .iter()
                    .any(|r| !arr(&r["files"]).is_empty() || !arr(&r["deleted"]).is_empty());
                target["delta"] = json!({"base_snapshot_id":base["snapshot_id"]});
                target = transport::expand(base, target)?;
                if !changed {
                    delivery::authorize(&b, &target, &p["permit"], "apply")?;
                    b["metadata"] = transport::metadata(&target);
                    b["baseline"] = target.clone();
                    storage::set_baseline_ref(&mut b)?;
                }
            }
            if !previous.is_null() {
                save(
                    self.dir
                        .join("previous-bindings")
                        .join(format!("{t}-{}.json", id())),
                    &previous,
                )?
            }
            {
                let _timer = metrics::phase("task_branch");
                projection::initialize(&mut b)?;
            }
            self.index.seed_checkout(&self.dir, &b);
            self.persist(&b)?;
            let mut result = if changed {
                let mut request = p.clone();
                request["operation_id"] = json!(format!("delivery-{}", s(&target["snapshot_id"])));
                request["target"] = target;
                let local = b["baseline"].clone();
                self.reconcile(&mut b, &mut request, Some(local))?
            } else {
                self.status_for(&b, Some(b["baseline"].clone()), false, p)?
            };
            result["initial_capture"] = metrics;
            self.store_binding(t, b);
            return Ok(result);
        }
        for (i, r) in rows.iter().enumerate() {
            unique(r, &rows[..i])?
        }
        let roots = self.roots()?;
        let root = child(&inside(s(&p["workspace_root"]), &roots)?, t)?;
        let mut b = if previous.is_object() {
            ensure!(
                previous["task_root"] == json!(root)
                    && previous["released"] != true
                    && (previous["binding_id"] == p["binding_id"]
                        || previous["binding_id"] == p["previous_binding_id"] && idle(&previous)),
                "COLLABORATION_BINDING_CONFLICT"
            );
            previous["binding_id"] = p["binding_id"].clone();
            previous
        } else {
            ensure!(
                !root.exists() || fs::read_dir(&root)?.next().is_none(),
                "COLLABORATION_DIRECTORY_ALREADY_EXISTS"
            );
            fs::create_dir_all(&root)?;
            binding(p, &root, vec![])
        };
        self.persist(&b)?;
        for r in rows {
            if repo(&b, rid(r)).is_object() {
                continue;
            }
            let info = inspect(Path::new(s(&r["local_path"])), url(r), &roots)?;
            let base = Path::new(s(&info["repo_root"]));
            let commit = s(&r["base_commit_sha"]);
            if git(base, &["cat-file", "-e", &format!("{commit}^{{commit}}")]).is_err() {
                git(
                    base,
                    &[
                        "fetch",
                        "--no-tags",
                        "--",
                        s(&info["matched_remote"]),
                        commit,
                    ],
                )?;
            }
            let mut item = r.clone();
            item["files"] = json!([]);
            item["mapped_repo_root"] = json!(base);
            item["local_worktree_path"] = json!(child(&root, s(&r["rel_path"]))?);
            item["common_git_dir"] = info["common_git_dir"].clone();
            item["task_branch"] = json!(format!("workspace/sync/{t}/{}", rid(r)));
            create(&item, &json!({"task_id":t,"state":self.dir}))?;
            let worktree = Path::new(s(&item["local_worktree_path"]));
            let identity = gix_ops::repo_identity(worktree)?;
            ensure!(
                identity.common_git_dir == Path::new(s(&item["common_git_dir"])),
                "COLLABORATION_REPOSITORY_IDENTITY_CHANGED"
            );
            item["git_dir"] = json!(identity.git_dir);
            item["git_index_path"] = json!(identity.git_dir.join("index"));
            b["repositories"].as_array_mut().unwrap().push(item);
            self.persist(&b)?
        }
        let local = self.scan(&b, false)?;
        if b["baseline"].is_null() {
            b["baseline"] = local.clone();
            storage::set_baseline_ref(&mut b)?;
            self.persist(&b)?
        }
        let result = self.status_for(&b, Some(local), false, p)?;
        self.store_binding(t, b);
        Ok(result)
    }
    pub(super) fn initialize(&mut self, b: &mut Value, p: &Value) -> Result<Value> {
        let op = identifier(s(&p["operation_id"]))?;
        identifier(s(&p["binding_id"]))?;
        let sig = sha(json!([
            p["task_id"],
            p["session_generation"],
            p["session_revision"],
            p["repositories"]
        ])
        .to_string());
        let j = &b["initialization"];
        if j["operation_id"] == op {
            ensure!(
                j["signature"] == sig && j["binding_id"] == p["binding_id"],
                "COLLABORATION_INITIALIZATION_CHANGED"
            );
            if j["receipt"].is_object() {
                return Ok(j["receipt"].clone());
            }
        } else {
            ensure!(
                j.is_null() || j["receipt"].is_object(),
                "COLLABORATION_INITIALIZATION_PENDING"
            );
            ensure!(
                b["directory_mode"] == "MAPPED"
                    && p["previous_binding_id"] == b["binding_id"]
                    && p["session_generation"].as_u64()
                        > b["metadata"]["session_generation"].as_u64(),
                "COLLABORATION_INITIALIZATION_CHANGED"
            );
            ensure!(
                inputs(p)?.len() == arr(&b["repositories"]).len()
                    && arr(&b["repositories"])
                        .iter()
                        .all(|r| repo(p, rid(r)).is_object()),
                "COLLABORATION_REPOSITORY_SET_MISMATCH"
            );
            for r in inputs(p)? {
                ensure!(
                    is_sha(s(&r["target"])) && r["url"] == repo(b, rid(r))["repo_url"],
                    "COLLABORATION_INITIALIZATION_CHANGED"
                )
            }
            b["initialization"] = json!({"operation_id":op,"signature":sig,"binding_id":p["binding_id"],"completed":[]});
            self.persist(b)?;
        }
        for r in arr(&b["repositories"]) {
            let cwd = path(r);
            ensure!(
                common(cwd)? == Path::new(s(&r["common_git_dir"]))
                    && dunce::canonicalize(git(cwd, &["rev-parse", "--absolute-git-dir"])?)?
                        == Path::new(s(&r["git_dir"])),
                "COLLABORATION_REPOSITORY_IDENTITY_CHANGED"
            );
            let target = s(&repo(p, rid(r))["target"]);
            if git(cwd, &["cat-file", "-e", &format!("{target}^{{commit}}")]).is_err() {
                git(cwd, &["fetch", "--no-tags", "--", url(r), target])?;
            }
            ensure!(
                !git(cwd, &["ls-tree", "-r", target])?
                    .lines()
                    .any(|v| v.starts_with("160000 ")),
                "COLLABORATION_LINK_OR_SUBMODULE_UNSUPPORTED"
            )
        }
        let mut receipt = vec![];
        for i in 0..arr(&b["repositories"]).len() {
            let r = b["repositories"][i].clone();
            let cwd = path(&r);
            let target = s(&repo(p, rid(&r))["target"]);
            let clean = || -> Result<bool> {
                Ok(git(cwd, &["rev-parse", "HEAD"])? == target
                    && git(cwd, &["status", "--porcelain", "--ignored"])?.is_empty())
            };
            let done = arr(&b["initialization"]["completed"]).contains(&r["task_repository_id"]);
            if !done || !clean()? {
                git(cwd, &["reset", "--hard", target])?;
                git(cwd, &["clean", "-ffdx"])?;
                ensure!(clean()?, "COLLABORATION_INITIALIZATION_NOT_CLEAN");
                if !done {
                    b["initialization"]["completed"]
                        .as_array_mut()
                        .unwrap()
                        .push(r["task_repository_id"].clone())
                }
            }
            b["repositories"][i]["base_commit_sha"] = json!(target);
            b["repositories"][i]["task_branch"] =
                json!(git(cwd, &["rev-parse", "--abbrev-ref", "HEAD"])?);
            self.persist(b)?;
            receipt.push(json!({"task_repository_id":rid(&r),"head":target,"clean":true}))
        }
        b["binding_id"] = p["binding_id"].clone();
        for k in ["session_generation", "session_revision"] {
            b["metadata"][k] = p[k].clone()
        }
        b["metadata"]["snapshot_id"] = json!("");
        b["metadata"]["source"] = json!("INITIAL");
        for k in ["target", "baseline", "conflict_set_id"] {
            b[k] = Value::Null
        }
        for k in ["errors", "conflicts"] {
            b[k] = json!([])
        }
        b["applied"] = json!({});
        b["released"] = json!(false);
        b["suspended"] = json!(false);
        b.as_object_mut().unwrap().remove("stagedDelivery");
        self.detach(s(&p["task_id"]), false);
        b["baseline"] = self.scan(b, false)?;
        storage::set_baseline_ref(&mut *b)?;
        b["initialization"]["receipt"] = json!({"task_id":p["task_id"],"operation_id":op,"binding_id":p["binding_id"],"repositories":receipt});
        self.persist(b)?;
        Ok(b["initialization"]["receipt"].clone())
    }
}

pub fn task_path(home: &Path, p: &Value) -> Result<PathBuf> {
    let dir = resources::state(home, "collaboration");
    let file = dir
        .join("collaboration/bindings")
        .join(format!("{}.json", identifier(s(&p["taskId"]))?));
    let binding = read(file)?;
    ensure!(binding["task_id"] == p["taskId"], "IDE_MAPPING_REQUIRED");
    let root = resolve(&binding, p)?;
    inside(&root, &resources::roots(&read(dir.join("host.json"))?)?)
}

pub(super) fn resolve(b: &Value, p: &Value) -> Result<PathBuf> {
    let r = repo(b, identifier(s(&p["taskRepositoryId"]))?);
    ensure!(
        r.is_object()
            && r["generation"].is_string()
            && r["generation"] == p["generation"]
            && (b["released"] != true || b["suspended"] == true)
            && crate::git::mapping_key(s(&r["repo_url"]))
                == crate::git::mapping_key(s(&p["remoteUrl"])),
        "IDE_MAPPING_REQUIRED"
    );
    let root = path(r);
    ensure!(
        crate::git::common(root)? == Path::new(s(&r["common_git_dir"]))
            && dunce::canonicalize(git(root, &["rev-parse", "--absolute-git-dir"])?)?
                == Path::new(s(&r["git_dir"]))
            && git(root, &["symbolic-ref", "--short", "HEAD"])? == r["task_branch"],
        "IDE_MAPPING_REQUIRED"
    );
    Ok(root.to_owned())
}
