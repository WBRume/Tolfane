use super::*;
const MAX_BATCH_BYTES: u64 = 32 * 1024 * 1024;
const PACK_THRESHOLD: usize = 512;

// Batch cold imports into Git packs. The wire format contains byte counts and
// raw contents only: a path or payload cannot become a fast-import command.
pub(super) fn store(
    dir: &Path,
    files: &[(PathBuf, fs::Metadata)],
    cold: bool,
) -> Result<Vec<String>> {
    let mut ids = Vec::with_capacity(files.len());
    let mut rest = files;
    while !rest.is_empty() {
        let mut size = 0;
        let n = if cold && files.len() >= PACK_THRESHOLD {
            rest.iter()
                .take_while(|(_, m)| {
                    size += m.len() + 100;
                    size <= MAX_BATCH_BYTES
                })
                .count()
        } else {
            0
        };
        let batch = if n > 0 {
            &rest[..n]
        } else if cold && rest[0].1.len() >= MAX_BATCH_BYTES - 100 {
            &rest[..1]
        } else {
            rest
        };
        let output = if n > 0 {
            let mut buf = Vec::with_capacity(size.min(MAX_BATCH_BYTES) as usize);
            for (i, (path, metadata)) in batch.iter().enumerate() {
                let mark = i + 1;
                let len = metadata.len();
                write!(buf, "blob\nmark :{mark}\ndata {len}\n")?;
                let read = std::io::copy(&mut fs::File::open(path)?.take(len + 1), &mut buf)?;
                ensure!(read == len, "SNAPSHOT_FILE_CHANGED_DURING_CAPTURE");
                writeln!(buf, "\nget-mark :{mark}")?;
            }
            buf.extend_from_slice(b"done\n");
            shadow(dir, &["fast-import", "--quiet", "--done"], Some(&buf))?
        } else {
            let mut paths = String::new();
            for (path, _) in batch {
                let path = path.to_string_lossy().replace('\\', "/");
                ensure!(!path.contains(['\r', '\n']), "INVALID_SNAPSHOT_PATH");
                paths.push_str(&path);
                paths.push('\n');
            }
            shadow(
                dir,
                &["hash-object", "-w", "--no-filters", "--stdin-paths"],
                Some(paths.as_bytes()),
            )?
        };
        let out = std::str::from_utf8(&output)?;
        ensure!(
            out.lines().count() == batch.len(),
            "SNAPSHOT_FILE_CHANGED_DURING_CAPTURE"
        );
        for oid in out.lines() {
            ensure!(is_sha(oid), "INVALID_SNAPSHOT_OID");
            ids.push(oid.to_owned());
        }
        rest = &rest[batch.len()..];
    }
    Ok(ids)
}

#[test]
fn packed_initial_snapshot_matches_unfiltered_git_and_incremental_capture() -> Result<()> {
    let t = tempfile::tempdir()?;
    let dir = t.path().join("objects-store");
    fs::create_dir(&dir)?;
    git(&dir, &["init", "--bare", "--quiet"])?;
    let mut files = vec![];
    for i in 0..PACK_THRESHOLD {
        let path = t.path().join(format!("源 {i}"));
        let mut data = format!("{}\r\ncommit refs/heads/bad\n", i % 500).into_bytes();
        data.extend([0, 255]);
        if i == 0 {
            data.clear();
        }
        fs::write(&path, data)?;
        files.push((path.clone(), path.metadata()?));
    }
    let ids = store(&dir, &files, true)?;
    ensure!(text(&dir, &["for-each-ref"])?.is_empty(), "unexpected ref");
    for idx in [0, 1, 499, 511] {
        let blob = shadow(&dir, &["cat-file", "blob", &ids[idx]], None)?;
        assert_eq!(blob, fs::read(&files[idx].0)?);
    }
    assert_eq!(ids, store(&dir, &files, false)?);
    fs::write(&files[1].0, b"modified")?;
    assert!(store(&dir, &files, true).is_err());
    Ok(())
}
