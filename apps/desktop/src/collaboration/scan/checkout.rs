//! A watcher notification is a hint, not a verdict on checkout contents.
use super::*;

const CHANGED: &str = "SNAPSHOT_FILE_CHANGED_DURING_CAPTURE";

impl Index {
    pub fn verify_cut(&self, cut: &Value) -> Result<()> {
        self.verify_set(cut, |key, r, hints| {
            let cache = self
                .cache
                .get(key)
                .filter(|v| v.sealed)
                .context("COLLABORATION_CHECKOUT_REQUIRED")?;
            let root = path(r);
            let (clean, _) = metrics::parallel(
                || {
                    let _timer = metrics::phase("verify_status");
                    Ok(raw(
                        root,
                        &[
                            "--no-optional-locks",
                            "-c",
                            "core.fsmonitor=false",
                            "status",
                            "--porcelain",
                            "--untracked-files=all",
                            "--ignore-submodules=none",
                        ],
                        &[],
                        None,
                    )?
                    .is_empty())
                },
                || {
                    let _timer = metrics::phase("verify_stamps");
                    identity(r)?;
                    ensure!(
                        inventory(root, cache.files.keys())? == cache.stamps,
                        CHANGED
                    );
                    Ok(())
                },
            )?;
            // Index refreshes are common in IDEs. Check flags and stages
            // again, but only rehash contents if the filters, a tracked file
            // or the completeness of watcher notifications are in doubt.
            let uncertain = hints.iter().any(|name| {
                name == "*"
                    || cache.files.contains_key(name)
                    || matches!(
                        name.as_str(),
                        ".git/config" | ".git/config.worktree" | ".git/info/attributes"
                    )
            });
            if uncertain || hints.contains(".git/index") {
                let list = tracked(root, true)?;
                ensure!(list.keys().eq(cache.files.keys()), CHANGED);
                if uncertain {
                    verify_clean(root, &list)?;
                    ensure!(
                        inventory(root, cache.files.keys())? == cache.stamps,
                        CHANGED
                    );
                }
            }
            Ok(clean)
        })
    }

    // Drain pre-existing hints for all repositories together and drop the lock
    // before filesystem calls. Recheck the entire set once if anything changed
    // while we were verifying, including an already checked repository.
    fn verify_set(
        &self,
        cut: &Value,
        mut verify: impl FnMut(&str, &Value, &BTreeSet<String>) -> Result<bool>,
    ) -> Result<()> {
        let task = s(&cut["task_id"]);
        let repos: Vec<_> = arr(&cut["repositories"])
            .iter()
            .map(|r| (format!("{task}:{}:{}", rid(r), path(r).display()), r))
            .collect();
        for _ in 0..2 {
            let pending: Vec<_> = {
                let mut dirty = self.dirty.lock();
                repos
                    .iter()
                    .map(|(key, _)| dirty.remove(key).unwrap_or_default())
                    .collect()
            };
            let mut clean = true;
            for ((key, r), hints) in repos.iter().zip(&pending) {
                clean &= verify(key, r, hints)?;
            }
            let dirty = self.dirty.lock();
            let concurrent = repos
                .iter()
                .any(|(key, _)| dirty.get(key).is_some_and(|x| !x.is_empty()));
            if !concurrent && clean {
                return Ok(());
            }
            if !concurrent && pending.iter().all(BTreeSet::is_empty) {
                break;
            }
        }
        bail!(CHANGED)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_during_later_repository_recheck_earlier_repo_only_once() -> Result<()> {
        let index = Index::default();
        let cut = json!({"task_id":"t", "repositories":[
            {"task_repository_id":"first","local_worktree_path":"a"},
            {"task_repository_id":"second","local_worktree_path":"b"}
        ]});
        for continuous in [false, true] {
            index.dirty.lock().clear();
            let mut calls = 0;
            let result = index.verify_set(&cut, |_, repo, hints| {
                calls += 1;
                if rid(repo) == "second" && (continuous || calls == 2) {
                    index
                        .dirty
                        .lock()
                        .entry("t:first:a".into())
                        .or_default()
                        .insert("scratch.tmp".into());
                }
                if calls == 3 {
                    assert!(hints.contains("scratch.tmp"));
                }
                Ok(true)
            });
            assert_eq!(calls, 4);
            assert_eq!(result.is_err(), continuous);
        }
        Ok(())
    }
}
