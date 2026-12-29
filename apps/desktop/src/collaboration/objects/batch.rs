//! Read immutable Git blobs in bounded groups. A batch is local to one
//! operation. Verify the response order, sizes and every content identity.
use super::*;

const LIMIT: usize = 64 * 1024 * 1024;
pub(crate) fn read_blobs(
    root: &Path,
    ids: &[&str],
    bare: bool,
    mut visit: impl FnMut(&str, &[u8]) -> Result<()>,
) -> Result<()> {
    let command = |mode: &str, ids: &[&str]| {
        let mut args = vec![];
        if bare {
            args.push("--git-dir=.")
        }
        args.extend(["--no-replace-objects", "cat-file", mode]);
        let query = ids.join("\n") + "\n";
        metrics::count("n_git_batches", 1);
        raw(root, &args, &[], Some(query.as_bytes()))
    };
    for names in ids.chunks(2048) {
        ensure!(
            names.iter().all(|v| crate::git::is_sha(v)),
            "Invalid Git object id"
        );
        let headers = String::from_utf8(command("--batch-check", names)?)?;
        let mut sizes = vec![];
        for (oid, header) in names.iter().zip(headers.lines()) {
            let len = header
                .strip_prefix(&format!("{oid} blob "))
                .context("CORRUPT_LOCAL_CONTENT_OBJECT")?
                .parse::<usize>()?;
            ensure!(len <= LIMIT, "COLLABORATION_FILE_TOO_LARGE");
            sizes.push(len);
        }
        ensure!(
            sizes.len() == names.len() && headers.lines().count() == names.len(),
            "CORRUPT_LOCAL_CONTENT_OBJECT"
        );
        let mut start = 0;
        while start < names.len() {
            let mut end = start;
            let mut bytes = 0;
            while end < names.len() && (start == end || bytes + sizes[end] <= 8 * 1024 * 1024) {
                bytes += sizes[end];
                end += 1;
            }
            let content = command("--batch", &names[start..end])?;
            let mut data = content.as_slice();
            for i in start..end {
                let oid = names[i];
                let n = sizes[i];
                let header = format!("{oid} blob {n}\n");
                data = data
                    .strip_prefix(header.as_bytes())
                    .context("CORRUPT_LOCAL_CONTENT_OBJECT")?;
                ensure!(data.get(n) == Some(&10), "CORRUPT_LOCAL_CONTENT_OBJECT");
                visit(oid, &data[..n])?;
                data = &data[n + 1..];
            }
            ensure!(data.is_empty(), "CORRUPT_LOCAL_CONTENT_OBJECT");
            start = end;
        }
    }
    Ok(())
}
impl Objects {
    /// Look up the immutable blobs, never the path or commit of a previous
    /// task. Only our private transfer store can satisfy this fast path.
    pub(crate) fn cached_blobs<'a>(
        &self,
        ids: impl Iterator<Item = &'a str>,
    ) -> Result<HashMap<String, Value>> {
        let mut found = HashMap::new();
        if !self.dir.join("objects").is_dir() {
            return Ok(found);
        }
        let keys = ids
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let dir = self.dir.to_string_lossy();
        for group in keys.chunks(400) {
            let slots = vec!["?"; group.len()].join(",");
            let mut stmt = self.db.prepare_cached(&format!(
                "SELECT oid,sha256,size,content FROM identities JOIN locations USING(oid)
                 WHERE git_dir=? AND oid IN ({slots})"
            ))?;
            let params = std::iter::once(dir.as_ref()).chain(group.iter().copied());
            let mut rows = stmt.query(rusqlite::params_from_iter(params))?;
            while let Some(row) = rows.next()? {
                let oid: String = row.get(0)?;
                ensure!(crate::git::is_sha(&oid), "Invalid blob ID");
                let sha: String = row.get(1)?;
                let size: u64 = row.get(2)?;
                let content: String = row.get(3)?;
                digest(&sha)?;
                digest(&content)?;
                ensure!(size <= LIMIT as u64, "COLLABORATION_FILE_TOO_LARGE");
                found.insert(
                    oid,
                    json!({"sha256":sha, "size":size,"content_sha256":content}),
                );
            }
        }
        if !found.is_empty() {
            let query = found
                .keys()
                .map(|oid| format!("{oid}\n"))
                .collect::<String>();
            let headers = String::from_utf8(raw(
                &self.dir,
                &[
                    "--git-dir=.",
                    "--no-replace-objects",
                    "cat-file",
                    "--batch-check",
                ],
                &[],
                Some(query.as_bytes()),
            )?)?;
            ensure!(
                headers.lines().eq(found
                    .iter()
                    .map(|(oid, v)| format!("{oid} blob {}", v["size"]))),
                "CORRUPT_LOCAL_CONTENT_OBJECT"
            );
        }
        Ok(found)
    }

    // Reuse directory probes only for this request. A location is not a
    // cache hit until Git independently verifies the object below.
    pub(super) fn locations<'a>(
        &self,
        keys: impl Iterator<Item = &'a str>,
    ) -> Result<HashMap<String, (PathBuf, String, u64)>> {
        let keys = keys
            .filter(|key| !self.pending.contains_key(*key))
            .collect::<Vec<_>>();
        let mut dirs = HashMap::new();
        let mut found = HashMap::new();
        for chunk in keys.chunks(400) {
            for key in chunk {
                digest(key)?;
            }
            let slots = vec!["?"; chunk.len()].join(",");
            let mut cmd=self.db.prepare_cached(&format!(
                "SELECT sha256,git_dir,oid,size FROM identities JOIN locations USING(oid) WHERE sha256 IN ({slots}) ORDER BY sha256,oid,git_dir"
            ))?;
            let mut rows = cmd.query(rusqlite::params_from_iter(chunk))?;
            while let Some(row) = rows.next()? {
                let key: String = row.get(0)?;
                let dir = PathBuf::from(row.get::<_, String>(1)?);
                if *dirs
                    .entry(dir.clone())
                    .or_insert_with(|| dir.join("objects").exists())
                {
                    found.entry(key).or_insert((dir, row.get(2)?, row.get(3)?));
                }
            }
            // Also honor commit-backed locations and reject dangling records.
            for key in chunk {
                if !found.contains_key(*key) {
                    if let Some(v) = self.lookup(key)? {
                        found.insert((*key).to_owned(), v);
                    }
                }
            }
        }
        Ok(found)
    }
    pub fn verified(&self, keys: &[&str]) -> Result<HashMap<String, Vec<u8>>> {
        let mut groups: BTreeMap<PathBuf, BTreeMap<String, (&str, u64)>> = BTreeMap::new();
        let mut out = HashMap::new();
        let indexed = self.locations(keys.iter().copied())?;
        for &key in keys {
            if let Some((_, data)) = self.pending.get(key) {
                ensure!(sha(data) == key, "CORRUPT_LOCAL_CONTENT_OBJECT");
                out.insert(key.into(), data.clone());
            } else {
                let (dir, id, n) = indexed
                    .get(key)
                    .cloned()
                    .context("LOCAL_CONTENT_OBJECT_MISSING")?;
                groups.entry(dir).or_default().insert(id, (key, n));
            }
        }
        for (dir, group) in groups {
            let keys = group.keys().map(String::as_str).collect::<Vec<_>>();
            read_blobs(&dir, &keys, true, |id, bytes| {
                let (key, len) = group[id];
                ensure!(
                    sha(bytes) == key && bytes.len() as u64 == len,
                    "CORRUPT_LOCAL_CONTENT_OBJECT"
                );
                out.insert(key.into(), bytes.to_vec());
                Ok(())
            })?;
        }
        Ok(out)
    }
}
