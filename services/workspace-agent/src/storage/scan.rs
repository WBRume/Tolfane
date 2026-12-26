//! Read immutable Git objects, never a mutable checkout or active branch.
use super::*;
fn language(name: &str) -> Option<&'static str> {
    let n = name.to_lowercase();
    if [".d.ts", ".min.js", ".min.css"]
        .iter()
        .any(|s| n.ends_with(s))
    {
        return None;
    }
    if n.rsplit('/').skip(1).any(|v| {
        v.starts_with('.')
            || matches!(
                v,
                "node_modules"
                    | "venv"
                    | "__pycache__"
                    | "dist"
                    | "build"
                    | "target"
                    | "release"
                    | "coverage"
                    | "backups"
                    | "uploads"
                    | "tmp"
                    | "output"
                    | "vendor"
            )
    }) {
        return None;
    }
    Some(match n.rsplit_once('.')?.1 {
        "py" => "Python",
        "ts" | "tsx" => "TypeScript",
        "vue" => "Vue",
        "js" | "mjs" | "cjs" | "jsx" => "JavaScript",
        "rs" => "Rust",
        "go" => "Go",
        "java" => "Java",
        "kt" => "Kotlin",
        "cs" => "C#",
        "cpp" => "C++",
        "c" => "C",
        "h" => "C/C++",
        "css" | "scss" | "less" => "CSS",
        "html" => "HTML",
        "sql" => "SQL",
        "sh" => "Shell",
        "yml" | "yaml" | "toml" => "Config",
        "json" => "JSON",
        _ => return None,
    })
}
fn module(name: &str) -> String {
    let group = |s: &str| {
        matches!(
            s,
            "src"
                | "app"
                | "lib"
                | "pkg"
                | "internal"
                | "packages"
                | "apps"
                | "services"
                | "modules"
                | "domains"
                | "components"
        )
    };
    let mut directories = name.split('/').collect::<Vec<_>>();
    directories.pop();
    match directories.as_slice() {
        [] => "(root)".into(),
        [a, b, c, ..] if group(a) && group(b) => format!("{b}/{c}"),
        [a, b, ..] if group(a) => format!("{a}/{b}"),
        [a, b, c, ..] if group(b) => format!("{a}/{c}"),
        [a, ..] => a.to_string(),
    }
}
fn history(node: &Node, base: &Path, commit: &str, since: i64) -> Result<Vec<Value>> {
    let log = git_bytes(
        node,
        base,
        &[
            "log",
            &format!("--max-age={since}"),
            "-n180",
            "--date=short",
            "--encoding=UTF-8",
            "--numstat",
            "-z",
            "--format=%x00%h%x00%ct%x00%ad%x00%s",
            "--no-ext-diff",
            "--no-textconv",
            "--no-notes",
            "--no-show-signature",
            "--no-color",
            commit,
            "--",
        ],
        &[],
        &[],
    )?;
    let text = String::from_utf8_lossy(&log);
    let mut rows = text.split('\0');
    let mut commits = Vec::new();
    let mut current = Value::Null;
    while let Some(row) = rows.next() {
        if row.is_empty() {
            let Some(hash) = rows.next() else { break };
            if hash.is_empty() {
                continue;
            }
            if current["files"].as_array().is_some_and(|a| !a.is_empty()) {
                commits.push(current);
            }
            let timestamp: i64 = rows.next().context("Missing timestamp")?.parse()?;
            let date = rows.next().context("Missing date")?;
            let subject = rows.next().context("Missing subject")?;
            current =
                json!({"hash":hash,"timestamp":timestamp,"date":date,"subject":subject,"files":[]});
        } else if let Some(files) = current["files"].as_array_mut() {
            let parts = row
                .trim_start_matches('\n')
                .splitn(3, '\t')
                .collect::<Vec<_>>();
            if let [ins, del, path] = parts.as_slice() {
                let actual = if path.is_empty() {
                    rows.next();
                    rows.next().context("Missing rename destination")?
                } else {
                    *path
                };
                if language(actual).is_some() {
                    files.push(json!([
                        actual,
                        ins.parse::<u64>().unwrap_or_default(),
                        del.parse::<u64>().unwrap_or_default()
                    ]));
                }
            }
        }
    }
    if current["files"].as_array().is_some_and(|a| !a.is_empty()) {
        commits.push(current);
    }
    commits.sort_by_key(|v| v["timestamp"].as_i64());
    Ok(commits)
}
fn files(node: &Node, base: &Path, commit: &str) -> Result<Vec<Value>> {
    let output = git_bytes(node, base, &["ls-tree", "-rlz", commit], &[], &[])?;
    let text = std::str::from_utf8(&output)?;
    let mut paths = Vec::new();
    for row in text.split_terminator('\0') {
        let (header, path) = row.split_once('\t').context("Invalid Git row")?;
        let fields = header.split_whitespace().collect::<Vec<_>>();
        if fields.len() != 4 || !matches!(fields[0], "100644" | "100755") {
            continue;
        }
        let len = fields[3].parse::<usize>()?;
        if let Some(lang) = language(path).filter(|_| (1..=1_500_000).contains(&len)) {
            paths.push((path, lang, fields[2], len));
            if paths.len() >= 4000 {
                break;
            }
        }
    }
    let mut files = Vec::new();
    for group in paths.chunks(32) {
        let ids = group.iter().map(|p| p.2).collect::<Vec<_>>();
        let mut lines = Vec::new();
        git::batch(node, base, &ids, |_, b| {
            lines.push(if b.iter().take(1024).any(|&c| c == 0) {
                0
            } else {
                b.iter().filter(|&&c| c == b'\n').count() + usize::from(!b.ends_with(b"\n"))
            });
            Ok(())
        })?;
        for ((path, lang, _, size), loc) in group.iter().zip(lines) {
            if loc > 0 {
                files.push(json!({"path":path,"name":path.rsplit('/').next(),"module":module(path),"loc":loc,"lang":lang,"stamp":[size,0,0]}))
            }
        }
    }
    Ok(files)
}
pub(super) fn scan(node: &Node, p: &Value) -> Result<Value> {
    let dir = workspace(node, p)?;
    let item = Spec::parse(&p["repository"])?;
    let pins = if p["pinned"].is_string() {
        json!({item.relative.clone():p["pinned"]})
    } else {
        Value::Null
    };
    let lock = node.lock(&format!("scan:{}", workspaces::name(&dir)?));
    let _guard = acquire(node, &lock)?;
    let spec = [item];
    let entry = workspaces::group(node, Some(&dir), &spec, &pins, false, |list| {
        Ok(list[0].clone())
    })?;
    let in_use = node.lock(&format!("scan-base:{}", pathstr(&entry.base)?));
    let _lease = acquire(node, &in_use)?;
    let base = entry.base(node)?;
    let shallow = child(base, "shallow")?;
    let shallow = if shallow.is_file() {
        sha(fs::read(shallow)?)
    } else {
        String::new()
    };
    if p["known_commit"] == entry.sha && p["known_shallow"].as_str().unwrap_or_default() == shallow
    {
        return Ok(json!({"commit":entry.sha,"shallow":shallow,"unchanged":true}));
    }
    let since = p["since"].as_f64().context("Missing timestamp")? as i64;
    Ok(
        json!({"commit":entry.sha,"shallow":shallow,"files":files(node,base,&entry.sha)?,"commits":history(node,base,&entry.sha,since).ok()}),
    )
}
