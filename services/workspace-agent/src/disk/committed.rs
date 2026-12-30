//! Streaming Git object import. Object IDs and checkout policy select durable
//! content mappings independent of any particular worktree admin directory.
use super::*;
use std::io::{BufRead, BufReader, Read, Seek};

const KNOWN_CACHE_LIMIT: usize = 500_000;

struct BatchFile {
    name: String,
    mode: String,
    oid: String,
    size: usize,
}
pub fn inventory(t: &Task, request: &[Value], canonical: bool) -> Result<Vec<Value>> {
    let packed = pack::catalog(t.node, t.id)?;
    let mut output = vec![];
    for item in request {
        let scope = required(item, "rel_path")?;
        let repo = t.repo(scope)?;
        let commit = repository::oid(required(item, "base_commit_sha")?)?;
        let tree = storage::git_output(
            t.node,
            &repo.path,
            &["ls-tree", "-rz", "-l", commit, "--"],
            &[],
            &[],
        )?;
        let mut reader = BufReader::new(tree);
        let mut paths = vec![];
        let mut record = Vec::new();
        loop {
            t.check()?;
            record.clear();
            let read = reader.read_until(0, &mut record)?;
            if read == 0 {
                break;
            }
            ensure!(record.pop() == Some(0), "invalid ls-tree record");
            let row = std::str::from_utf8(&record).context("invalid ls-tree record")?;
            let (header, name) = row.split_once('\t').context("invalid ls-tree record")?;
            if !collaboration::under(t, scope, name)? {
                continue;
            }
            inventory::safe(name)?;
            let mut cols = header.split_whitespace();
            let mode = cols.next().context("mode")?;
            ensure!(
                cols.next() == Some("blob") && matches!(mode, "100644" | "100755" | "120000"),
                "submodule not supported"
            );
            let oid = repository::oid(cols.next().context("oid")?)?;
            let size = cols.next().context("size")?.parse::<usize>()?;
            ensure!(size <= blobs::MAX as usize, "committed file exceeds 64 MiB");
            ensure!(cols.next().is_none(), "invalid ls-tree record");
            paths.push(BatchFile {
                name: name.to_owned(),
                mode: mode.to_owned(),
                oid: oid.to_owned(),
                size,
            });
        }
        paths.sort_by(|left, right| left.name.cmp(&right.name));
        let forms = if canonical {
            BTreeMap::new()
        } else {
            handoff::forms(
                &repo,
                &paths.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
                Some(commit),
            )?
        };
        // Cache Git object identities, never another task's paths, blob
        // permissions or visibility. Authorization below is task-local even
        // on a hit. A fresh ls-tree pins the commit. The same Git object
        // survives fast-forwards, so share only its content identity by policy.
        let ns = "committed";
        let key = format!("{}:{canonical}", required(repo.entry, "key")?);
        let gate = t.node.lock(&format!("committed:{key}"));
        let _guard = gate.lock();
        let cached = t.node.get(ns, &key)?.unwrap_or_default();
        let mut known = cached.clone();
        let mut pending = BTreeMap::new();
        for path in &paths {
            let id = path.key(&forms);
            let prior = &cached[&id];
            if let Some(digest) = prior["sha256"].as_str() {
                if packed
                    .get(digest)
                    .is_some_and(|(size, public)| *public && prior["size"] == *size)
                {
                    continue;
                }
                let file = binary::object(t.node, t.id, digest)?;
                if file
                    .metadata()
                    .is_ok_and(|m| m.is_file() && prior["size"] == m.len())
                {
                    continue;
                }
            }
            pending.insert(id, path);
        }
        if !pending.is_empty() {
            let missing: Vec<_> = pending.into_iter().collect();
            import(t, &repo, &missing, &mut known, &packed)?;
        }
        // Bound retained identities when a long-running task changes bases.
        if known
            .as_object()
            .is_some_and(|o| o.len() > KNOWN_CACHE_LIMIT)
        {
            let active = paths.iter().map(|e| e.key(&forms)).collect::<BTreeSet<_>>();
            known
                .as_object_mut()
                .unwrap()
                .retain(|oid, _| active.contains(oid));
        }
        if known != cached {
            t.node.put(ns, &key, &known)?;
        }
        let mut files = Vec::with_capacity(paths.len());
        for path in &paths {
            let mut row = known[&path.key(&forms)].clone();
            row["path"] = json!(path.name);
            row["mode"] = json!(path.mode);
            files.push(row);
        }
        let mut row = item.clone();
        row["files"] = Value::Array(files);
        output.push(row);
    }
    Ok(output)
}
impl BatchFile {
    fn key(&self, forms: &BTreeMap<String, String>) -> String {
        if self.mode != "120000" && forms.get(&self.name).is_some_and(|s| s == "crlf") {
            format!("{}:crlf", self.oid)
        } else {
            self.oid.clone()
        }
    }
}
fn import(
    t: &Task,
    repo: &Repo,
    mut paths: &[(String, &BatchFile)],
    known: &mut Value,
    packed: &BTreeMap<String, (u64, bool)>,
) -> Result<()> {
    let mut batch = batch::Batch::new(t, batch::Store::Public)?;
    let mut verified = Vec::new();
    while !paths.is_empty() {
        t.check()?;
        let mut input = String::new();
        let (mut size, mut n) = (0, 0);
        for (_, path) in paths {
            input.push_str(&path.oid);
            input.push('\n');
            size += path.size;
            n += 1;
            if size >= 8 * 1024 * 1024 || n == 2048 {
                break;
            }
        }
        // git_output enforces the same cancellation, deadline and bounded
        // stderr as other commands. Only one read buffer is resident.
        let file = storage::git_output(
            t.node,
            &repo.path,
            &["cat-file", "--batch"],
            input.as_bytes(),
            &[],
        )?;
        let mut reader = BufReader::new(file);
        for (key, path) in &paths[..n] {
            t.check()?;
            let mut header = String::new();
            reader.read_line(&mut header)?;
            ensure!(
                header == format!("{} blob {}\n", path.oid, path.size),
                "Git object mismatch"
            );
            let mut data = reader.by_ref().take(path.size as u64);
            let hash = if key.ends_with(":crlf") {
                let mut converted = tempfile::tempfile_in(child(&t.node.root, "transfers")?)?;
                blobs::process(&mut data, &mut converted, "crlf", blobs::MAX)?;
                converted.rewind()?;
                batch.ingest(t, converted)?
            } else if !packed.is_empty() && path.size <= pack::LIMIT as usize {
                // A matching digest is publishable only after an independent
                // read from the validated commit. Do not expose the private
                // index or any untracked content when opening a preview.
                let mut bytes = vec![0; path.size];
                data.read_exact(&mut bytes)?;
                let hash = blobs::small_hash(&bytes)?;
                if let Some(&(len, visible)) = packed.get(&hash.raw) {
                    ensure!(len == hash.size, "inconsistent Git object length");
                    if !visible {
                        verified.push(json!({"sha256":hash.raw,"size":len}));
                    }
                    hash
                } else {
                    batch.ingest(t, bytes.as_slice())?
                }
            } else {
                batch.ingest(t, &mut data)?
            };
            ensure!(data.limit() == 0, "truncated Git blob");
            let mut tail = [0u8];
            reader.read_exact(&mut tail)?;
            ensure!(tail[0] == b'\n', "invalid Git batch");
            known[key] = json!({"sha256":hash.raw,"content_sha256":hash.content,"size":hash.size});
        }
        ensure!(reader.fill_buf()?.is_empty(), "unexpected Git output");
        paths = &paths[n..];
    }
    batch.finish(t)?;
    if !verified.is_empty() {
        ensure!(
            pack::publish(t, &verified)?.is_empty(),
            "snapshot pack changed during import"
        );
    }
    Ok(())
}
