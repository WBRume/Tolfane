//! Provisional checkout. Nothing is bound or writable by the resource service
//! until the ready task presents the same repository set and the one-use ticket.
use super::*;
use crate::git::{git, repository_identity};

pub(super) struct Worktree {
    source: PathBuf,
    root: PathBuf,
    branch: String,
    head: String,
    unpublished: bool,
}
impl Worktree {
    pub(super) fn create(source: &Path, row: &Value, code: &str) -> Result<Self> {
        let name = source
            .file_name()
            .context("INVALID_REPOSITORY")?
            .to_string_lossy();
        let root = absolute(&source.with_file_name(format!("{name}-task-{code}")))?;
        ensure!(!root.try_exists()?, "任务目录已存在，请先核对");
        let head = s(&row["base_commit_sha"]);
        let branch = format!("workspace/checkout/{code}");
        let _timer = metrics::phase("create_worktree");
        git(
            source,
            &[
                "-c",
                projection::hooks(),
                "-c",
                "core.longpaths=true",
                "-c",
                "checkout.workers=10",
                "-c",
                "checkout.thresholdForParallelism=1000",
                "worktree",
                "add",
                "--no-track",
                "-b",
                &branch,
                "--",
                &root.to_string_lossy(),
                head,
            ],
        )?;
        Ok(Self {
            source: source.into(),
            root,
            branch,
            head: head.into(),
            unpublished: true,
        })
    }
    pub(super) fn publish(mut self) -> PathBuf {
        self.unpublished = false;
        self.root.clone()
    }
    fn discard(&self) -> Result<()> {
        // Never prune the user's other worktrees or force-remove edits, including
        // staged changes, ignored files, replacement branches and local commits.
        let reference = format!("refs/heads/{}", self.branch);
        ensure!(
            dunce::canonicalize(&self.root)? == self.root
                && git(&self.root, &["symbolic-ref", "HEAD"])? == reference
                && git(&self.root, &["rev-parse", "HEAD"])? == self.head
                && git(
                    &self.root,
                    &[
                        "--no-optional-locks",
                        "-c",
                        "core.fsmonitor=false",
                        "status",
                        "--porcelain",
                        "--ignored",
                        "--untracked-files=all",
                        "--ignore-submodules=none"
                    ]
                )?
                .is_empty(),
            "COLLABORATION_CHECKOUT_CHANGED"
        );
        scan::tracked(&self.root, true)?;
        git(
            &self.source,
            &[
                "-c",
                projection::hooks(),
                "-c",
                "core.longpaths=true",
                "worktree",
                "remove",
                "--",
                &self.root.to_string_lossy(),
            ],
        )?;
        git(
            &self.source,
            &[
                "-c",
                projection::hooks(),
                "update-ref",
                "-d",
                &reference,
                &self.head,
            ],
        )?;
        Ok(())
    }
}
impl Drop for Worktree {
    fn drop(&mut self) {
        if self.unpublished {
            let _ = self.discard();
        }
    }
}

pub(crate) struct Candidate {
    dir: PathBuf,
    task: String,
    ticket: String,
    inputs: Value,
    mapped: Value,
    pending: Vec<(usize, PathBuf)>,
    trees: Vec<Worktree>,
    proof: Option<(Value, Value, Value)>,
}
impl Candidate {
    pub(crate) fn materialize(&mut self) -> Result<()> {
        metrics::measure(&self.dir, "precheckout", || {
            for (i, source) in &self.pending {
                let row = &mut self.mapped[*i];
                let tree = Worktree::create(
                    source,
                    row,
                    &sha(json!([self.ticket, rid(row)]).to_string())[..12],
                )?;
                row["local_path"] = json!(tree.root);
                self.trees.push(tree);
            }
            Ok(Value::Null)
        })?;
        Ok(())
    }
}

fn same_set(left: &Value, right: &Value) -> bool {
    arr(left).len() == arr(right).len()
        && arr(left).iter().zip(arr(right)).all(|(a, b)| {
            REPO_FIELDS
                .into_iter()
                .chain(["local_path", "configured_git_url"])
                .all(|k| a[k] == b[k])
        })
}
impl Collaboration {
    pub(crate) fn plan_precheckout(&mut self, p: &Value) -> Result<Candidate> {
        let t = identifier(s(&p["task_id"]))?;
        ensure!(
            self.load(t)?.is_null() && !self.candidates.contains_key(t),
            "任务已有工作目录"
        );
        let inspected = metrics::measure(&self.dir.clone(), "plan_precheckout", || {
            let sources = binding::inputs(p)?
                .iter()
                .map(|r| s(&r["local_path"]).to_owned())
                .collect::<Vec<_>>();
            let roots = resources::grant(self.dir.parent().unwrap(), &sources, false)?;
            self.mapping_in(p, binding::MappingMode::Plan, &roots)
        })?;
        let mut pending = vec![];
        for (i, check) in arr(&inspected["checks"]).iter().enumerate() {
            let errors = arr(&check["errors"]);
            if errors.is_empty() {
                continue;
            }
            ensure!(
                errors
                    .iter()
                    .all(|e| matches!(s(e), "WORKTREE_DIRTY" | "HEAD_MISMATCH" | "DIRECTORY_BUSY")),
                "COLLABORATION_MAPPING_CHECK_FAILED"
            );
            pending.push((i, PathBuf::from(s(&check["local_path"]))));
        }
        Ok(Candidate {
            dir: self.dir.clone(),
            task: t.into(),
            ticket: id(),
            inputs: p["repositories"].clone(),
            mapped: p["repositories"].clone(),
            pending,
            trees: vec![],
            proof: None,
        })
    }
    pub(crate) fn stage_precheckout(&mut self, mut plan: Candidate) -> Result<Value> {
        let t = &plan.task;
        ensure!(
            self.load(t)?.is_null()
                && !self.candidates.contains_key(t)
                && !self.cuts.contains_key(t),
            "任务已有工作目录"
        );
        let mut roots = self.roots()?;
        roots.extend(plan.trees.iter().map(|v| v.root.clone()));
        let p = json!({"task_id":t,"repositories":plan.mapped});
        self.index.metrics.clear();
        let checked = metrics::measure(&self.dir.clone(), "precheckout_scan", || {
            let checks = self.mapping_in(&p, binding::MappingMode::Stage, &roots)?;
            ensure!(
                checks["ready"] == true,
                "COLLABORATION_MAPPING_CHECK_FAILED"
            );
            Ok(checks)
        });
        if let Err(error) = checked {
            self.index.close(t, false);
            return Err(error);
        }
        plan.proof = self.cuts.remove(t);
        let result = json!({"ticket":plan.ticket});
        self.candidates.insert(t.clone(), plan);
        Ok(result)
    }
    fn candidate(&self, p: &Value) -> Result<&Candidate> {
        self.candidates
            .get(s(&p["task_id"]))
            .filter(|c| p["ticket"] == c.ticket)
            .context("COLLABORATION_CHECKOUT_REQUIRED")
    }
    pub(super) fn discard_precheckout(&mut self, p: &Value) -> Result<Value> {
        let t = self.candidate(p)?.task.clone();
        if self.load(&t)?.is_null() && !self.cuts.contains_key(&t) {
            self.index.close(&t, false);
        }
        self.candidates.remove(&t);
        Ok(Value::Null)
    }
    pub(super) fn claim_precheckout(&mut self, p: &Value) -> Result<Value> {
        let plan = self.candidate(p)?;
        let t = plan.task.clone();
        ensure!(
            self.load(&t)?.is_null() && same_set(&plan.inputs, &p["repositories"]),
            "COLLABORATION_CHECKOUT_CHANGED"
        );
        let roots = self.roots()?;
        let mut rows = p["repositories"].clone();
        for (i, r) in rows
            .as_array_mut()
            .context("COLLABORATION_REPOSITORIES_REQUIRED")?
            .iter_mut()
            .enumerate()
        {
            let meta = repository_identity(Path::new(s(&r["local_path"])), url(r), &roots)?;
            if let Some((_, source)) = plan.pending.iter().find(|(j, _)| *j == i) {
                ensure!(
                    meta["repo_root"] == json!(source),
                    "COLLABORATION_CHECKOUT_CHANGED"
                );
                r["local_path"] = plan.mapped[i]["local_path"].clone();
            } else {
                ensure!(
                    meta["head_sha"] == r["base_commit_sha"],
                    "COLLABORATION_CHECKOUT_CHANGED"
                );
            }
        }
        ensure!(
            !self.cuts.contains_key(&t),
            "COLLABORATION_CHECKOUT_CHANGED"
        );
        let (key, cut, _) = plan
            .proof
            .as_ref()
            .context("COLLABORATION_CHECKOUT_REQUIRED")?;
        ensure!(*key == plan.mapped, "COLLABORATION_CHECKOUT_CHANGED");
        self.unoccupied(&t, arr(&cut["repositories"]))?;
        let mut grants = vec![];
        for w in &plan.trees {
            ensure!(
                dunce::canonicalize(&w.root)? == w.root,
                "COLLABORATION_CHECKOUT_CHANGED"
            );
            grants.push(w.root.to_string_lossy().into_owned());
        }
        if !grants.is_empty() {
            resources::grant(self.dir.parent().unwrap(), &grants, false)?;
        }
        // Carry only the paths and proof. prepare() must still verify_cut after
        // the server lease, current signed permit and target have arrived.
        let plan = self.candidates.remove(&t).unwrap();
        for tree in plan.trees {
            tree.publish();
        }
        let (_, cut, metrics) = plan.proof.context("COLLABORATION_CHECKOUT_REQUIRED")?;
        self.cuts.insert(t, (rows.clone(), cut, metrics));
        Ok(json!({"repositories":rows}))
    }
}
