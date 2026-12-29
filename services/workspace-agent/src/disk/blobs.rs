//! Immutable raw bytes and checkout-independent digests. Hashing and
//! EOL conversion are streaming, including CRLF split across input buffers.
use super::*;
use sha2::{Digest, Sha256};
use std::io;
pub const MAX: u64 = 64 * 1024 * 1024;
pub const PRIVATE_MAX: u64 = 2 * 1024 * 1024 * 1024;
pub fn check_hash(value: &str) -> Result<()> {
    ensure!(
        value.len() == 64
            && value
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')),
        "bad digest"
    );
    Ok(())
}
pub fn private_root(t: &Task) -> Result<PathBuf> {
    child(&t.snapshots()?, &format!("blobs/{}", t.id))
}
pub fn private(t: &Task, digest: &str) -> Result<PathBuf> {
    let path = loose(t, digest)?;
    pack::materialize(t.node, t.id, digest, &path, false)?;
    Ok(path)
}
pub fn loose(t: &Task, digest: &str) -> Result<PathBuf> {
    check_hash(digest)?;
    child(&private_root(t)?, &format!("{}/{digest}", &digest[..2]))
}
pub fn public(t: &Task, digest: &str) -> Result<PathBuf> {
    check_hash(digest)?;
    let path = binary::object(t.node, t.id, digest)?;
    pack::materialize(t.node, t.id, digest, &path, true)?;
    Ok(path)
}
pub fn open(p: &Path) -> Result<fs::File> {
    let path = absolute(p)?;
    ensure!(path.is_file(), "expected a regular file");
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000);
    }
    let file = options.open(path)?;
    let m = file.metadata()?;
    ensure!(m.is_file() && !link(&m), "unsafe file type");
    Ok(file)
}
pub fn read(p: &Path, max: u64) -> Result<Vec<u8>> {
    let mut b = Vec::new();
    open(p)?.take(max + 1).read_to_end(&mut b)?;
    ensure!(b.len() as u64 <= max, "file too large");
    Ok(b)
}
pub struct Hashes {
    pub raw: String,
    pub content: String,
    pub size: u64,
}
pub fn process(
    mut input: impl Read,
    mut output: impl Write,
    form: &str,
    limit: u64,
) -> Result<Hashes> {
    let mut hash = Sha256::new();
    let mut lf = None;
    let mut block = vec![0; 64 * 1024];
    let mut normalized = Vec::new();
    let mut converted = Vec::new();
    let mut pending = false;
    let mut size = 0;
    let mut binary = false;
    loop {
        let mut n = 0;
        while n < block.len() {
            let count = input.read(&mut block[n..])?;
            if count == 0 {
                break;
            }
            n += count;
        }
        if n == 0 {
            break;
        }
        let bytes = &block[..n];
        if size == 0 {
            binary = bytes[..n.min(8000)].contains(&0);
        }
        size += n as u64;
        ensure!(size <= limit, "object too large");
        // Pure LF text and binary data need one hash only. Fork the
        // digest at the first block whose normalized bytes can differ.
        if !binary && lf.is_none() && bytes.contains(&b'\r') {
            lf = Some(hash.clone());
        }
        hash.update(bytes);
        if binary || (lf.is_none() && form != "crlf") {
            output.write_all(bytes)?;
            continue;
        }
        normalized.clear();
        if !pending && !bytes.contains(&b'\r') {
            normalized.extend_from_slice(bytes);
        } else {
            for &b in bytes {
                if pending {
                    pending = false;
                    if b == b'\n' {
                        continue;
                    }
                }
                if b == b'\r' {
                    normalized.push(b'\n');
                    pending = true;
                } else {
                    normalized.push(b)
                }
            }
        }
        if let Some(h) = &mut lf {
            h.update(&normalized);
        }
        match form {
            "lf" => output.write_all(&normalized)?,
            "crlf" => {
                converted.clear();
                for &b in &normalized {
                    if b == b'\n' {
                        converted.push(b'\r')
                    }
                    converted.push(b)
                }
                output.write_all(&converted)?;
            }
            _ => output.write_all(bytes)?,
        }
    }
    let raw = hex::encode(hash.finalize());
    let content = lf.map_or_else(|| raw.clone(), |h| hex::encode(h.finalize()));
    Ok(Hashes { raw, content, size })
}
pub fn small_hash(bytes: &[u8]) -> Result<Hashes> {
    ensure!(bytes.len() <= pack::LIMIT as usize, "object too large");
    if bytes.contains(&b'\r') {
        return process(bytes, io::sink(), "", pack::LIMIT);
    }
    let raw = sha(bytes);
    Ok(Hashes {
        content: raw.clone(),
        raw,
        size: bytes.len() as u64,
    })
}
pub fn hash(path: &Path) -> Result<Hashes> {
    process(open(path)?, io::sink(), "", PRIVATE_MAX)
}
pub fn entry(h: &Hashes, mode: &str) -> Value {
    json!({"sha256":h.raw,"content_sha256":h.content,"size":h.size,"mode":mode})
}
pub(super) fn publish(tmp: tempfile::NamedTempFile, path: &Path, size: u64) -> Result<()> {
    if !path.try_exists()? {
        fs::create_dir_all(path.parent().context("parent")?)?;
        tmp.as_file().sync_all()?;
        if let Err(e) = tmp.persist_noclobber(path) {
            if e.error.kind() != io::ErrorKind::AlreadyExists {
                return Err(e.error.into());
            }
        }
    }
    ensure!(
        open(path)?.metadata()?.len() == size,
        "stored object size differs"
    );
    Ok(())
}
pub fn expose(t: &Task, item: &Value) -> Result<()> {
    let digest = required(item, "sha256")?;
    let target = binary::object(t.node, t.id, digest)?;
    let size = item["size"].as_u64().context("size")?;
    ensure!(size <= MAX, "object too large");
    if target.try_exists()? {
        ensure!(
            open(&target)?.metadata()?.len() == size,
            "object size differs"
        );
        return Ok(());
    }
    let source = private(t, digest)?;
    fs::create_dir_all(target.parent().context("parent")?)?;
    // Both paths are immutable and owned by the node, never a user checkout.
    if fs::hard_link(&source, &target).is_err() && !target.try_exists()? {
        let mut tmp = tempfile::NamedTempFile::new_in(target.parent().context("parent")?)?;
        let hash = process(open(&source)?, &mut tmp, "", MAX)?;
        ensure!(hash.raw == digest && hash.size == size, "checksum mismatch");
        publish(tmp, &target, size)?;
    }
    Ok(())
}
pub fn safe_target(relative: &str, bytes: &[u8]) -> Result<()> {
    let target = std::str::from_utf8(bytes)?;
    ensure!(
        !target.is_empty() && !target.starts_with('/') && !target.contains(['\0', '\\', ':']),
        "unsafe link"
    );
    let mut depth = relative.matches('/').count();
    for p in target.split('/') {
        ensure!(
            matches!(p, "." | "..") || !p.ends_with([' ', '.']),
            "nonportable link component"
        );
        ensure!(
            !p.eq_ignore_ascii_case(".git") && !p.eq_ignore_ascii_case("git~1"),
            "link to Git metadata"
        );
        match p {
            "" | "." => (),
            ".." => depth = depth.checked_sub(1).context("outbound link")?,
            _ => depth += 1,
        }
    }
    Ok(())
}
pub fn mode(m: &fs::Metadata) -> &'static str {
    if m.file_type().is_symlink() {
        return "120000";
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if m.permissions().mode() & 0o111 != 0 {
            return "100755";
        }
    }
    "100644"
}
pub fn set_mode(path: &Path, mode: &str) -> Result<()> {
    ensure!(matches!(mode, "100644" | "100755"), "bad mode");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(
            path,
            fs::Permissions::from_mode(if mode == "100755" { 0o755 } else { 0o644 }),
        )?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}
/// On XFS the clone is an immutable point-in-time source; hash it after
/// cloning so the digest cannot race with a concurrent writer.
pub fn copy(
    t: &Task,
    source: &Path,
    target: &mut tempfile::NamedTempFile,
    form: &str,
) -> Result<Hashes> {
    let input = open(source)?;
    #[cfg(target_os = "linux")]
    if t.node.strategy == "xfs_reflink" && form.is_empty() {
        use std::os::unix::fs::MetadataExt;
        // OverlayFS and the snapshot store have distinct superblocks. Stream
        // through the hashing reader on that boundary, never trust an upper
        // path as a substitute for the descriptor the caller opened.
        if input.metadata()?.dev() == target.as_file().metadata()?.dev() {
            storage::reflink(&input, target.as_file())?;
            return process(target.as_file(), io::sink(), "", PRIVATE_MAX);
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = t;
    process(input, target, form, PRIVATE_MAX)
}
pub fn install(
    t: &Task,
    source: &Path,
    dest: &Path,
    relative: &str,
    item: &Value,
    form: &str,
) -> Result<()> {
    let parent = absolute(dest.parent().context("missing parent")?)?;
    fs::create_dir_all(&parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(&parent)?;
    let mode = required(item, "mode")?;
    let h = copy(t, source, &mut tmp, form)?;
    ensure!(
        item["sha256"] == h.raw && item["size"] == h.size && item["content_sha256"] == h.content,
        "corrupt object"
    );
    tmp.as_file().sync_all()?;
    if mode == "120000" {
        let target = read(source, 4096)?;
        safe_target(relative, &target)?;
        #[cfg(unix)]
        {
            let path = tmp.into_temp_path();
            fs::remove_file(&path)?;
            std::os::unix::fs::symlink(std::str::from_utf8(&target)?, &path)?;
            fs::rename(path, dest)?;
            return Ok(());
        }
    } else {
        set_mode(tmp.path(), mode)?;
    }
    tmp.persist(dest)?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn split_eol_and_binary() -> Result<()> {
        let mut input = vec![b'a'; 65535];
        input.extend_from_slice(b"\r\nb\rc\n");
        let mut output = Vec::new();
        let digest = process(&input[..], &mut output, "lf", MAX)?;
        assert!(output.ends_with(b"a\nb\nc\n"));
        assert_eq!(digest.content, sha(&output));
        assert_eq!(digest.raw, sha(&input));
        input[12] = 0;
        output.clear();
        let digest = process(&input[..], &mut output, "crlf", MAX)?;
        assert_eq!(digest.raw, digest.content);
        assert_eq!(output, input);
        assert!(process(&input[..], io::sink(), "", 10).is_err());
        Ok(())
    }
    #[test]
    fn deferred_hash_and_checkout_conversion() -> Result<()> {
        let mut input = vec![b'b'; 65536];
        input.extend_from_slice(b"abc\n");
        let mut output = vec![];
        let digest = process(&input[..], &mut output, "crlf", MAX)?;
        assert_eq!(digest.raw, digest.content);
        assert_eq!(digest.raw, sha(&input));
        assert!(output.ends_with(b"abc\r\n"));
        input.extend_from_slice(b"def\r\n");
        output.clear();
        let digest = process(&input[..], &mut output, "lf", MAX)?;
        assert!(output.ends_with(b"abc\ndef\n"));
        assert_eq!(digest.content, sha(&output));
        assert_eq!(digest.raw, sha(&input));
        Ok(())
    }
    #[test]
    fn local_link_only() {
        assert!(safe_target("a/b", b"../x").is_ok());
        for name in ["/tmp", "../.git/HEAD", "../../etc", "C:/path"] {
            assert!(safe_target("a/b", name.as_bytes()).is_err());
        }
    }
}
