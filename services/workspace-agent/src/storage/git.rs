//! Git transport policy, checkout safety and immutable commit resolution.
pub(super) use super::process::optional;
use super::*;
use std::io::{BufRead, BufReader};
pub(super) fn oid(s: &str) -> bool {
    matches!(s.len(), 40 | 64)
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}
pub fn repo_key(url: &str) -> String {
    if let Some((scheme, rest)) = url.split_once("://") {
        let rest = rest.split('#').next().unwrap_or_default();
        let (server, tail) = rest.split_once('/').unwrap_or((rest, ""));
        let (user, host) = server
            .rsplit_once('@')
            .map_or((String::new(), server), |(u, h)| (format!("{u}@"), h));
        let mut normalized = format!(
            "{}://{}{}{}",
            scheme.to_lowercase(),
            user,
            host.to_lowercase(),
            format!("/{tail}").trim_end_matches('/')
        );
        if let Some((path, q)) = tail.split_once('?') {
            normalized = format!(
                "{}://{}{}{base}?{q}",
                scheme.to_lowercase(),
                user,
                host.to_lowercase(),
                base = format!("/{path}").trim_end_matches('/')
            )
        }
        sha(normalized)
    } else if cfg!(windows) && Path::new(url).is_absolute() {
        sha(url.replace('/', "\\").to_lowercase())
    } else {
        sha(url)
    }
}
pub(super) fn refs(node: &Node, url: &str) -> Result<Value> {
    let url = allowed_url(node, url)?;
    let output = git(
        node,
        &node.root,
        &["ls-remote", "--heads", "--tags", "--", &url],
    )?;
    let mut result = Vec::new();
    for line in output.lines() {
        if let Some((id, name)) = line.split_once('\t') {
            for (prefix, kind) in [("refs/heads/", "BRANCH"), ("refs/tags/", "TAG")] {
                if let Some(name) = name.strip_prefix(prefix) {
                    result.push(json!([kind, name, id]));
                }
            }
        }
    }
    Ok(Value::Array(result))
}
fn link_key(path: &str) -> String {
    if cfg!(any(windows, target_os = "macos")) {
        path.to_lowercase()
    } else {
        path.into()
    }
}
fn safe_link<'a>(name: &'a str, target: &'a str, links: &'a BTreeMap<String, String>) -> bool {
    // Expand links in path order, before applying "..". Lexical normalization alone
    // misses escapes where an intermediate link redirects the next parent lookup.
    let mut parts = name.split('/').collect::<Vec<_>>();
    parts.pop();
    let mut pending = target.split('/').rev().collect::<Vec<_>>();
    let mut depth = 0;
    while let Some(piece) = pending.pop() {
        match piece {
            "" | "." => continue,
            ".." => {
                if parts.pop().is_none() {
                    return false;
                }
            }
            value
                if matches!(
                    value.to_ascii_lowercase().trim_end_matches(['.', ' ']),
                    ".git" | "git~1"
                ) =>
            {
                return false
            }
            value => {
                parts.push(value);
                if let Some(next) = links.get(&link_key(&parts.join("/"))) {
                    depth += 1;
                    if depth > 40 {
                        return false;
                    }
                    parts.pop();
                    pending.extend(next.split('/').rev());
                }
            }
        }
    }
    true
}
pub(super) fn batch(
    node: &Node,
    base: &Path,
    ids: &[&str],
    mut process: impl FnMut(&str, &[u8]) -> Result<()>,
) -> Result<()> {
    let query = ids.join("\n") + "\n";
    let output = git_bytes(node, base, &["cat-file", "--batch"], query.as_bytes(), &[])?;
    let mut rows = output.as_slice();
    for id in ids {
        let end = rows
            .iter()
            .position(|b| *b == b'\n')
            .context("Missing object")?;
        let fields = std::str::from_utf8(&rows[..end])?
            .split_whitespace()
            .collect::<Vec<_>>();
        ensure!(
            fields.len() == 3 && fields[0] == *id && fields[1] == "blob",
            "Invalid object"
        );
        let len = fields[2].parse::<usize>()?;
        rows = &rows[end + 1..];
        ensure!(rows.len() > len && rows[len] == b'\n', "Truncated Git data");
        process(id, &rows[..len])?;
        rows = &rows[len + 1..];
    }
    Ok(())
}
pub fn validate_commit(node: &Node, base: &Path, commit: &str) -> Result<()> {
    ensure!(oid(commit), "Invalid commit");
    let key = format!("{}:{commit}", pathstr(base)?);
    if node.get("verified_commits", &key)?.is_some() {
        return Ok(());
    }
    let output = git_output(
        node,
        base,
        &["ls-tree", "-rlz", "--full-tree", commit],
        &[],
        &[],
    )?;
    let mut listing = BufReader::new(output);
    let mut record = Vec::new();
    let mut candidates: BTreeMap<String, (bool, Vec<String>, usize)> = BTreeMap::new();
    let lfs = || {
        fault(
            422,
            "GIT_LFS_UNSUPPORTED",
            "当前创建工作区暂不支持包含 Git LFS 的仓库，请移除 LFS 依赖或改用非 LFS 仓库",
        )
    };
    loop {
        record.clear();
        if listing.read_until(0, &mut record)? == 0 {
            break;
        }
        checkpoint(node)?;
        ensure!(record.pop() == Some(0), "Truncated Git listing");
        let row = std::str::from_utf8(&record)?;
        let (head, path) = row.split_once('\t').context("Invalid Git entry")?;
        let fields = head.split_whitespace().collect::<Vec<_>>();
        ensure!(fields.len() == 4, "Missing object size");
        if fields[0] == "160000" {
            return Err(fault(
                422,
                "GIT_SUBMODULE_UNSUPPORTED",
                "当前创建工作区暂不支持包含 Git 子模块的仓库，请移除子模块或改用不含子模块的仓库",
            ));
        }
        ensure!(
            path.split('/').all(|s| !matches!(
                s.to_ascii_lowercase().trim_end_matches(['.', ' ']),
                "" | ".git" | "git~1"
            )),
            "Unsafe checkout path"
        );
        let name = path.rsplit('/').next().unwrap_or("").to_ascii_lowercase();
        if name == ".lfsconfig" {
            return Err(lfs());
        }
        let attr = name == ".gitattributes";
        let size: usize = fields[3].parse()?;
        if attr || fields[0] == "120000" || size <= 1024 {
            ensure!(size <= 1024 * 1024, "Oversized attribute or link");
            let entry = candidates.entry(fields[2].to_owned()).or_default();
            entry.0 |= attr;
            entry.2 = size;
            if fields[0] == "120000" {
                entry.1.push(path.to_owned())
            }
        }
    }
    let mut links = BTreeMap::new();
    let unsafe_link = || fault(422, "GIT_UNSAFE_SYMLINK", "仓库包含越界符号链接。");
    let mut remaining = candidates.iter();
    loop {
        let mut bytes = 0;
        let mut ids = Vec::new();
        for (id, (_, _, len)) in remaining.by_ref() {
            ids.push(id.as_str());
            bytes += len;
            if bytes >= 16 * 1024 * 1024 || ids.len() >= 8192 {
                break;
            }
        }
        if ids.is_empty() {
            break;
        }
        batch(node, base, &ids, |id, content| {
            let (attr, paths, _) = &candidates[id];
            for path in paths {
                let value = std::str::from_utf8(content).map_err(|_| unsafe_link())?;
                if value.is_empty()
                    || value.len() > 4096
                    || value.starts_with('/')
                    || value.contains(['\\', ':', '\0'])
                    || links.insert(link_key(path), value.to_owned()).is_some()
                {
                    return Err(unsafe_link());
                }
            }
            if content.starts_with(b"version https://git-lfs.github.com/spec/v1")
                || content.starts_with(b"version https://hawser.github.com/spec/v1")
                || (*attr
                    && String::from_utf8_lossy(content).lines().any(|s| {
                        !s.trim_start().starts_with('#')
                            && s.split_whitespace().skip(1).any(|a| a == "filter=lfs")
                    }))
            {
                return Err(lfs());
            }
            Ok(())
        })?
    }
    if links
        .iter()
        .any(|(name, target)| !safe_link(name, target, &links))
    {
        return Err(unsafe_link());
    }
    node.put("verified_commits", &key, &json!(true))
}
pub fn verify(node: &Node, base: &Path, checkout: &Path) -> Result<()> {
    let path = child(checkout, ".git")?;
    ensure!(
        within(base, &node.root.join("repos")) && path.is_file() && path.metadata()?.len() <= 4096,
        "Invalid worktree"
    );
    let control = fs::read_to_string(&path)?;
    let dir = absolute(Path::new(
        control
            .trim_end()
            .strip_prefix("gitdir: ")
            .context("Invalid gitdir")?,
    ))?;
    ensure!(
        dir.parent()
            .is_some_and(|parent| workspace_core::same_path(parent, &base.join("worktrees"))),
        "Invalid worktree owner"
    );
    let back = fs::read_to_string(child(&dir, "gitdir")?)?;
    ensure!(
        workspace_core::same_path(&absolute(Path::new(back.trim_end()))?, &path)
            && fs::read_to_string(child(&dir, "commondir")?)?.trim() == "../..",
        "Git common directory mismatch"
    );
    Ok(())
}
pub(super) fn clone_bare(node: &Node, source: &str, path: &Path) -> Result<bool> {
    let origin = |p: &Path| -> Result<()> {
        let remote = git(
            node,
            p,
            &["config", "--local", "--get", "remote.origin.url"],
        )?;
        if repo_key(&remote) != repo_key(source) {
            return Err(fault(
                409,
                "GIT_REMOTE_MISMATCH",
                "Git 远端地址与绑定不一致。",
            ));
        }
        Ok(())
    };
    if path.exists() {
        origin(path)?;
        return Ok(false);
    }
    let tmp = tempfile::Builder::new()
        .prefix(".clone-")
        .tempdir_in(path.parent().context("Missing repository parent")?)?;
    let staged = tmp.path().join("repo.git");
    git(
        node,
        tmp.path(),
        &[
            "clone",
            "--bare",
            "--no-local",
            "--",
            source,
            pathstr(&staged)?,
        ],
    )?;
    for (k, v) in [
        ("remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*"),
        ("gc.auto", "0"),
        ("maintenance.auto", "false"),
        ("core.trustctime", "true"),
        ("core.checkStat", "default"),
        ("core.hooksPath", "/dev/null"),
    ] {
        git(node, &staged, &["config", "--local", k, v])?;
    }
    origin(&staged)?;
    fs::rename(&staged, path)?;
    Ok(true)
}
pub(super) fn revision(node: &Node, base: &Path, reference: &str) -> Result<String> {
    let v = git(
        node,
        base,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{reference}^{{commit}}"),
        ],
    )?;
    ensure!(oid(&v), "Invalid commit");
    Ok(v)
}
pub(super) fn fetch(
    node: &Node,
    base: &Path,
    item: &Spec,
    pin: Option<&str>,
    start: u64,
) -> Result<(String, String)> {
    if let Some(id) = pin {
        ensure!(oid(id), "Invalid pinned object");
        if let Ok(fixed) = revision(node, base, id) {
            return Ok((item.reference.clone(), fixed));
        }
    }
    let mut name = item.reference.clone();
    if name.is_empty() {
        let refs = git(
            node,
            base,
            &["ls-remote", "--symref", "--", "origin", "HEAD"],
        )?;
        name = refs
            .lines()
            .find_map(|v| {
                v.strip_prefix("ref: refs/heads/")?
                    .split_once('\t')
                    .map(|v| v.0)
            })
            .context("No default Git branch")?
            .into();
    }
    let (src, dst) = if item.ref_type == RefType::Tag {
        ("refs/tags/", "refs/tags/")
    } else {
        ("refs/heads/", "refs/remotes/origin/")
    };
    let (src, dst) = (format!("{src}{name}"), format!("{dst}{name}"));
    git(node, base, &["check-ref-format", &src])?;
    let key = format!("{}:{dst}", pathstr(base)?);
    if !node
        .get("fetch", &key)?
        .is_some_and(|v| v.as_u64().unwrap_or_default() >= start)
    {
        git(
            node,
            base,
            &[
                "fetch",
                "--no-recurse-submodules",
                "--no-tags",
                "--no-auto-maintenance",
                "--no-write-fetch-head",
                "--refmap=",
                "--",
                "origin",
                &format!("+{src}:{dst}"),
            ],
        )?;
        node.put("fetch", &key, &json!(super::workspaces::tick()))?;
    }
    Ok((name, revision(node, base, pin.unwrap_or(&dst))?))
}
pub(super) fn commit(node: &Node, base: &Path, id: &str) -> Result<Value> {
    let out = git(
        node,
        base,
        &[
            "show",
            "--no-patch",
            "--no-show-signature",
            "--format=%H%x00%an%x00%ae%x00%aI%x00%cn%x00%ce%x00%cI%x00%B",
            id,
            "--",
        ],
    )?;
    let attrs = out.splitn(8, '\0').collect::<Vec<_>>();
    ensure!(attrs.len() == 8 && attrs[0] == id, "Commit mismatch");
    Ok(
        json!({"sha":id,"author_name":attrs[1],"author_email":attrs[2],"authored_at":attrs[3],"committer_name":attrs[4],"committer_email":attrs[5],"committed_at":attrs[6],"message":attrs[7]}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resolves_intermediate_symlink_before_parent_components() {
        let links = BTreeMap::from([
            ("nested/alias".into(), "..".into()),
            ("loop".into(), "loop".into()),
        ]);
        assert!(safe_link("nested/file", "../root", &links));
        assert!(!safe_link("file", "nested/alias/../escape", &links));
        assert!(!safe_link("file", "nested/alias/.Git/config", &links));
        assert!(!safe_link("file", "loop", &links));
    }
}
