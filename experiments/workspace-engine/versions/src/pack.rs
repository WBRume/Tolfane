//! A bounded immutable pack for a single owner's changes. Integrity is
//! separate from authorization: neither a SHA nor a projection is a permit.
use super::*;
const MAX_BYTES: usize = 128 * 1024 * 1024;
type Entries = BTreeMap<String, (String, String, usize)>;

pub fn commit(
    base: &Map,
    base_id: &str,
    owner: &str,
    store: &Path,
    edits: &BTreeMap<String, Vec<u8>>,
) -> Result<String> {
    let mut entries = Entries::new();
    for (name, bytes) in edits {
        let before = base.get(name).context("unknown base path")?;
        let file = safe_file(Path::new("base"), name)?;
        ensure!(
            leaf(&fs::read(&file)?, file.metadata()?.mode()) == *before,
            "stale base"
        );
        entries.insert(name.clone(), (before.clone(), sha(bytes), bytes.len()));
    }
    let header = serde_json::to_vec(&(base_id, owner, entries))?;
    let mut data = (header.len() as u64).to_be_bytes().to_vec();
    data.extend(header);
    for bytes in edits.values() {
        ensure!(
            bytes.len() <= MAX_BYTES.saturating_sub(data.len()),
            "pack too large"
        );
        data.extend(bytes);
    }
    let id = sha(&data);
    save(store, &id, &data)?;
    fs::File::open(store)?.sync_all()?;
    Ok(id)
}

pub fn export(root: &Path, store: &Path, base_id: &str, owner: &str, id: &str) -> Result<Map> {
    ensure!(
        id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid pack key"
    );
    let p = safe_file(store, id)?;
    ensure!(
        fs::metadata(&p)?.len() <= MAX_BYTES as u64,
        "oversized pack"
    );
    let bytes = fs::read(p)?;
    ensure!(sha(&bytes) == id && bytes.len() >= 8, "corrupt pack");
    let offset = usize::try_from(u64::from_be_bytes(bytes[..8].try_into()?))?;
    let (header, mut body) = bytes[8..]
        .split_at_checked(offset)
        .context("header length")?;
    let (pinned, author, entries): (String, String, Entries) = serde_json::from_slice(header)?;
    ensure!(pinned == base_id && author == owner, "wrong owner or base");
    let mut changes = Vec::new();
    for (path, (prev, digest, size)) in entries {
        let (raw, rest) = body.split_at_checked(size).context("truncated body")?;
        ensure!(sha(raw) == digest, "wrong payload");
        safe_file(root, &path)?;
        changes.push((path, prev, raw));
        body = rest;
    }
    ensure!(body.is_empty(), "unclaimed data");
    let mut results = Map::new();
    for (path, before, raw) in changes {
        results.insert(path.clone(), install(root, &path, &before, raw)?);
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn refuses_foreign_owner_corruption_links_and_stale_base() -> Result<()> {
        let root = env::temp_dir().join(format!("version-check-{}", std::process::id()));
        fs::create_dir(&root)?;
        let file = root.join("input");
        fs::write(&file, b"first")?;
        let previous = leaf(b"first", file.metadata()?.mode());
        let mut rows = Entries::new();
        rows.insert("input".into(), (previous.clone(), sha(b"last"), 4));
        let header = serde_json::to_vec(&("pin", "A", rows))?;
        let mut data = (header.len() as u64).to_be_bytes().to_vec();
        data.extend(header);
        data.extend(b"last");
        let id = sha(&data);
        save(&root, &id, &data)?;
        assert!(export(&root, &root, "pin", "B", &id).is_err());
        assert!(export(&root, &root, "wrong", "A", &id).is_err());
        assert!(safe_file(&root, "../input").is_err());
        symlink(&file, root.join("link"))?;
        assert!(safe_file(&root, "link").is_err());
        fs::hard_link(&file, root.join("hard"))?;
        assert!(safe_file(&root, "input").is_err());
        fs::remove_file(root.join("hard"))?;
        fs::write(&file, b"local")?;
        assert!(export(&root, &root, "pin", "A", &id).is_err());
        assert_eq!(fs::read(&file)?, b"local");
        fs::write(&file, b"first")?;
        export(&root, &root, "pin", "A", &id)?;
        assert_eq!(fs::read(&file)?, b"last");
        fs::write(root.join(&id), b"tampered")?;
        assert!(export(&root, &root, "pin", "A", &id).is_err());
        assert!(save(&root, &id, &data).is_err());
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
