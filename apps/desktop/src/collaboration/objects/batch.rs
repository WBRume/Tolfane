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
    pub fn verified(&self, keys: &[&str]) -> Result<HashMap<String, Vec<u8>>> {
        let mut groups: BTreeMap<PathBuf, BTreeMap<String, (&str, u64)>> = BTreeMap::new();
        let mut out = HashMap::new();
        for &key in keys {
            if let Some((_, data)) = self.pending.get(key) {
                ensure!(sha(data) == key, "CORRUPT_LOCAL_CONTENT_OBJECT");
                out.insert(key.into(), data.clone());
            } else {
                let (dir, id, n) = self.lookup(key)?.context("LOCAL_CONTENT_OBJECT_MISSING")?;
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
