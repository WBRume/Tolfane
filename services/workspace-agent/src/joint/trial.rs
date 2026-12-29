//! Throwaway Git object store. Fetch and replay never touch task refs or indexes.
use super::*;
use crate::storage::{allowed_url, git_trial};
use std::time::{Duration, Instant};
use trees::Body;
pub(super) type Changes = Map<String, Body>;
type Merge = (Option<String>, Vec<String>);
#[derive(Debug)]
pub(super) struct Budget;
impl std::fmt::Display for Budget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Git trial budget")
    }
}
impl std::error::Error for Budget {}
fn bounded(
    node: &Node,
    folder: &Path,
    args: &[&str],
    data: &[u8],
    env: &[(&str, &str)],
    deadline: Instant,
) -> Result<(bool, Vec<u8>)> {
    if Instant::now() >= deadline {
        return Err(Budget.into());
    }
    let end = deadline.min(Instant::now() + Duration::from_secs(10));
    let reply = git_trial(node, folder, args, data, env, end);
    if Instant::now() >= end {
        return Err(Budget.into());
    }
    reply
}
pub(super) fn remote(node: &Node, repo: &Repo, deadline: Instant) -> Result<String> {
    let url = allowed_url(node, &repo.repo_url)?;
    let branch = format!("refs/heads/{}", repo.branch_name);
    let run = |args: &[&str]| bounded(node, &node.root, args, &[], &[], deadline);
    ensure!(
        run(&["check-ref-format", &branch])?.0,
        "Invalid target branch"
    );
    let (ok, out) = run(&["ls-remote", "--exit-code", "--refs", "--", &url, &branch])?;
    let (oid, actual) = std::str::from_utf8(&out)?
        .trim()
        .split_once('\t')
        .context("Missing remote branch")?;
    ensure!(
        ok && actual == branch
            && matches!(oid.len(), 40 | 64)
            && oid
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
        "Unknown target"
    );
    Ok(oid.to_owned())
}
pub(super) struct Trial<'a> {
    node: &'a Node,
    dir: tempfile::TempDir,
    env: Map<&'static str, String>,
    repo: &'a Repo,
    pub target: &'a str,
    pub base: &'a str,
    pub deadline: Instant,
    cache: parking_lot::Mutex<Map<(String, String), Merge>>,
}
impl<'a> Trial<'a> {
    pub fn new(
        node: &'a Node,
        owner: &Author,
        repo: &'a Repo,
        target: &'a str,
        deadline: Instant,
    ) -> Result<Self> {
        let dir = tempfile::tempdir_in(child(&node.root, "node")?)?;
        let checkout = if repo.rel_path == "." {
            owner.task(node)?
        } else {
            child(&owner.task(node)?, &repo.rel_path)?
        };
        let (ok, raw) = bounded(
            node,
            &checkout,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "objects",
            ],
            &[],
            &[],
            deadline,
        )?;
        let objects = std::str::from_utf8(&raw)?.trim();
        ensure!(
            ok && Path::new(objects).is_absolute(),
            "Invalid Git object store"
        );
        let env = Map::from([
            ("GIT_ALTERNATE_OBJECT_DIRECTORIES", objects.to_owned()),
            ("GIT_AUTHOR_NAME", "Delivery".into()),
            ("GIT_COMMITTER_NAME", "Delivery".into()),
            ("GIT_AUTHOR_EMAIL", "delivery@example.invalid".into()),
            ("GIT_COMMITTER_EMAIL", "delivery@example.invalid".into()),
            (
                "GIT_INDEX_FILE",
                dir.path()
                    .join("trial.index")
                    .to_str()
                    .context("Invalid index path")?
                    .to_owned(),
            ),
        ]);
        let object_format = if target.len() == 40 {
            "--object-format=sha1"
        } else {
            "--object-format=sha256"
        };
        ensure!(
            bounded(
                node,
                dir.path(),
                &["init", "-q", "--bare", object_format],
                &[],
                &[],
                deadline
            )?
            .0,
            "Git trial init failed"
        );
        let trial = Self {
            node,
            repo,
            base: &repo.base_commit_sha,
            target,
            env,
            dir,
            deadline,
            cache: Default::default(),
        };
        if target != trial.base {
            trial.run(
                &[
                    "fetch",
                    "--no-tags",
                    "--no-write-fetch-head",
                    "--",
                    &allowed_url(node, &repo.repo_url)?,
                    target,
                ],
                &[],
            )?;
            trial.run(&["merge-base", "--is-ancestor", trial.base, target], &[])?;
        }
        trial.tree(target, &Changes::new())?;
        Ok(trial)
    }
    fn execute(&self, args: &[&str], data: &[u8]) -> Result<(bool, Vec<u8>)> {
        let env: Vec<_> = self.env.iter().map(|(k, v)| (*k, v.as_str())).collect();
        bounded(self.node, self.dir.path(), args, data, &env, self.deadline)
    }
    fn run(&self, args: &[&str], data: &[u8]) -> Result<Vec<u8>> {
        let (ok, out) = self.execute(args, data)?;
        ensure!(ok, "Cannot prove Git delivery");
        Ok(out)
    }
    fn text(&self, args: &[&str], input: &[u8]) -> Result<String> {
        Ok(std::str::from_utf8(&self.run(args, input)?)?.trim().into())
    }
    pub fn paths(&self, old: &str, new: &str) -> Result<Set<String>> {
        let raw = self.run(
            &[
                "diff",
                "--name-only",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "-z",
                old,
                new,
            ],
            &[],
        )?;
        std::str::from_utf8(&raw)?
            .split('\0')
            .filter(|s| !s.is_empty())
            .map(|k| {
                trees::check(k)?;
                Ok(self.repo.key(k))
            })
            .collect()
    }
    // Bound process count, total bytes and command-line length independently.
    // Git omits missing names (including a deleted file). Any listed
    // non-blob, unexpected name, or malformed record aborts the proof.
    pub fn bodies(&self, rev: &str, keys: &[&String]) -> Result<Changes> {
        let mut wanted = Map::new();
        for key in keys {
            trees::check(key)?;
            let name = self.repo.relative(key).context("Invalid projection")?;
            wanted.insert(name, key.as_str());
        }
        if wanted.keys().map(|n| n.len() + 1).sum::<usize>() > 64 * 1024 {
            return Err(Budget.into());
        }
        let mut args = vec!["--literal-pathspecs", "ls-tree", "-l", "-z", rev, "--"];
        args.extend(wanted.keys().copied());
        let raw = self.run(&args, &[])?;
        let mut blobs = vec![];
        let mut result = Changes::new();
        let mut bytes = 0usize;
        for line in std::str::from_utf8(&raw)?.split_terminator('\0') {
            let (meta, name) = line.split_once('\t').context("Invalid Git entry")?;
            let fields: Vec<_> = meta.split_whitespace().collect();
            ensure!(
                fields.len() == 4
                    && matches!(fields[0], "100644" | "100755")
                    && fields[1] == "blob",
                "Non-regular Git change"
            );
            let key = wanted.remove(name).context("Unexpected Git path")?;
            let size = fields[3].parse::<usize>()?;
            bytes = bytes.saturating_add(size);
            if size > MAX_WRITE || bytes > 32 * 1024 * 1024 {
                return Err(Budget.into());
            }
            blobs.push((key, fields[0] == "100755", fields[2], size));
        }
        if blobs.is_empty() {
            return Ok(result);
        }
        let query = blobs
            .iter()
            .map(|(_, _, oid, _)| format!("{oid}\n"))
            .collect::<String>();
        let data = self.run(&["cat-file", "--batch"], query.as_bytes())?;
        let mut rest = data.as_slice();
        for (key, executable, oid, n) in blobs {
            let header = format!("{oid} blob {n}\n");
            rest = rest
                .strip_prefix(header.as_bytes())
                .context("Git object identity mismatch")?;
            ensure!(rest.get(n) == Some(&b'\n'), "Short Git batch");
            result.insert(key.to_owned(), Some((rest[..n].to_vec(), executable)));
            rest = &rest[n + 1..];
        }
        ensure!(rest.is_empty(), "Unexpected Git batch suffix");
        Ok(result)
    }
    pub fn blob(&self, rev: &str, key: &str) -> Result<Body> {
        trees::check(key)?;
        let relative = self.repo.relative(key).context("Invalid projection")?;
        let raw = self.run(
            &["--literal-pathspecs", "ls-tree", "-z", rev, "--", relative],
            &[],
        )?;
        if raw.is_empty() {
            return Ok(None);
        }
        let (header, name) = std::str::from_utf8(&raw)?
            .trim_end_matches('\0')
            .split_once('\t')
            .context("Invalid Git entry")?;
        let fields: Vec<_> = header.split_whitespace().collect();
        ensure!(
            name == relative
                && fields.len() == 3
                && matches!(fields[0], "100644" | "100755")
                && fields[1] == "blob",
            "Non-regular Git change"
        );
        let oid = fields[2];
        if self.text(&["cat-file", "-s", oid], &[])?.parse::<usize>()? > MAX_WRITE {
            return Err(Budget.into());
        }
        Ok(Some((
            self.run(&["cat-file", "blob", oid], &[])?,
            fields[0] == "100755",
        )))
    }
    pub fn tree(&self, start: &str, changes: &Changes) -> Result<String> {
        if changes.is_empty() {
            return self.text(
                &["rev-parse", "--verify", &format!("{start}^{{tree}}")],
                &[],
            );
        }
        self.run(&["read-tree", start], &[])?;
        // A single Git invocation writes all blobs, including SHA-256 repos.
        // Only server-generated numeric paths are passed to --stdin-paths.
        let input = tempfile::tempdir_in(self.dir.path())?;
        let mut paths = String::new();
        for (idx, (bytes, _)) in changes.values().flatten().enumerate() {
            let path = input.path().join(idx.to_string());
            fs::write(&path, bytes)?;
            let name = path
                .strip_prefix(self.dir.path())?
                .to_str()
                .context("Invalid buffer")?;
            paths.push_str(name);
            paths.push('\n');
        }
        let hashes = self.text(
            &["hash-object", "-w", "--no-filters", "--stdin-paths"],
            paths.as_bytes(),
        )?;
        let mut ids = hashes.lines();
        let mut index = vec![];
        for (key, value) in changes {
            trees::check(key)?;
            let path = self.repo.relative(key).context("Invalid repository path")?;
            let (mode, oid) = match value {
                Some((_, x)) => (
                    if *x { "100755" } else { "100644" },
                    ids.next().context("Incomplete Git hash output")?.to_owned(),
                ),
                None => ("0", "0".repeat(self.base.len())),
            };
            index.extend_from_slice(format!("{mode} {oid}\t{path}\0").as_bytes());
        }
        self.run(&["update-index", "-z", "--index-info"], &index)?;
        self.text(&["write-tree"], &[])
    }
    pub fn commit(&self, tree: &str, parents: &[&str]) -> Result<String> {
        let mut args = vec!["commit-tree", tree];
        for parent in parents {
            args.extend(["-p", *parent]);
        }
        self.text(&args, b"trial\n")
    }
    pub fn merge(&self, left: &str, right: &str) -> Result<Merge> {
        let pair = (left.to_owned(), right.to_owned());
        if let Some(row) = self.cache.lock().get(&pair) {
            return Ok(row.clone());
        }
        let (ok, out) = self.execute(
            &[
                "merge-tree",
                "--write-tree",
                "--name-only",
                "-z",
                left,
                right,
            ],
            &[],
        )?;
        let mut fields = std::str::from_utf8(&out)?.split('\0');
        let tree = fields.next().context("Missing merge tree")?;
        ensure!(
            tree.len() == self.base.len() && tree.bytes().all(|c| c.is_ascii_hexdigit()),
            "Invalid merge tree"
        );
        let conflicts = fields
            .take_while(|s| !s.is_empty())
            .take(6)
            .map(str::to_owned)
            .collect();
        let row = (ok.then(|| tree.to_owned()), conflicts);
        self.cache.lock().insert(pair, row.clone());
        Ok(row)
    }
    pub fn transplant(&self, values: &Changes) -> Result<Changes> {
        let proposed = self.commit(&self.tree(self.base, values)?, &[self.base])?;
        let tree = self
            .merge(self.target, &proposed)?
            .0
            .context("Remote edit overlaps")?;
        ensure!(
            self.merge(&proposed, self.target)?.0.as_ref() == Some(&tree),
            "Asymmetric merge"
        );
        values
            .keys()
            .map(|k| Ok((k.clone(), self.blob(&tree, k)?)))
            .collect()
    }
    pub fn patch(&self, candidate: &str) -> Result<Vec<u8>> {
        let patch = self.run(
            &[
                "diff",
                "--binary",
                "--full-index",
                "--no-renames",
                "--no-ext-diff",
                "--no-textconv",
                self.target,
                candidate,
            ],
            &[],
        )?;
        if patch.len() > 4_194_304 {
            return Err(Budget.into());
        }
        self.run(&["read-tree", self.target], &[])?;
        self.run(&["apply", "--cached", "--whitespace=nowarn", "-"], &patch)?;
        ensure!(
            self.text(&["write-tree"], &[])? == candidate,
            "Patch verification failed"
        );
        Ok(patch)
    }
}
