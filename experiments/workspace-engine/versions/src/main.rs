//! Immutable base, independent deltas and disposable XFS projections.
//! Input: an offline, private test directory owned exclusively by the runner.
mod pack;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    env, fs,
    io::Write,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Component, Path},
    time::Instant,
};

type Map = BTreeMap<String, String>;
const DOC: &str = "packages/util/time/src/duration.ts";

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn safe_file(root: &Path, path: &str) -> Result<std::path::PathBuf> {
    ensure!(fs::symlink_metadata(root)?.is_dir(), "invalid root");
    let mut p = root.to_owned();
    for item in Path::new(path).components() {
        ensure!(
            matches!(item,Component::Normal(c) if c!=".git"),
            "invalid path"
        );
        p.push(item);
        ensure!(!fs::symlink_metadata(&p)?.is_symlink(), "symlink");
    }
    let m = fs::symlink_metadata(&p)?;
    ensure!(m.is_file() && m.nlink() == 1, "special or shared file");
    Ok(p)
}
fn leaf(bytes: &[u8], mode: u32) -> String {
    format!("{}:{}", mode, sha(bytes))
}
fn scan(root: &Path) -> Result<Map> {
    let mut stack = vec![root.to_owned()];
    let mut entries = Map::new();
    let mut queue = Vec::new();
    while let Some(dir) = stack.pop() {
        ensure!(fs::symlink_metadata(&dir)?.is_dir(), "unsafe directory");
        for item in fs::read_dir(dir)? {
            let item = item?;
            let p = item.path();
            let m = item.metadata()?;
            let name = p
                .strip_prefix(root)?
                .to_str()
                .context("encoding")?
                .to_string();
            if m.is_dir() {
                stack.push(p);
                continue;
            }
            let digest = if m.is_symlink() {
                let target = fs::read_link(&p)?;
                leaf(target.as_os_str().as_encoded_bytes(), m.mode())
            } else {
                ensure!(m.is_file() && m.nlink() == 1, "special file");
                queue.push((name, p, m.mode()));
                continue;
            };
            entries.insert(name, digest);
        }
    }
    let workers = env::var("XFS_READERS")
        .unwrap_or_else(|_| "8".to_string())
        .parse::<usize>()?;
    ensure!((1..=16).contains(&workers), "readers");
    std::thread::scope(|scope| -> Result<()> {
        let tasks = queue
            .chunks(queue.len().div_ceil(workers).max(1))
            .map(|chunk| {
                scope.spawn(move || -> Result<Map> {
                    chunk
                        .iter()
                        .map(|(name, path, mode)| Ok((name.clone(), leaf(&fs::read(path)?, *mode))))
                        .collect()
                })
            })
            .collect::<Vec<_>>();
        for task in tasks {
            entries.extend(
                task.join()
                    .map_err(|_| anyhow::anyhow!("reader stopped"))??,
            );
        }
        Ok(())
    })?;
    Ok(entries)
}
fn save(dir: &Path, key: &str, bytes: &[u8]) -> Result<()> {
    ensure!(
        fs::symlink_metadata(dir)?.is_dir() && key == sha(bytes),
        "invalid id"
    );
    let dest = dir.join(key);
    if dest.try_exists()? {
        ensure!(
            fs::symlink_metadata(&dest)?.is_file() && fs::read(dest)? == bytes,
            "bad existing object"
        );
        return Ok(());
    }
    let mut f = fs::File::create_new(dir.join(format!("{key}.tmp")))?;
    f.write_all(bytes)?;
    f.sync_all()?;
    fs::rename(dir.join(format!("{key}.tmp")), dest)?;
    Ok(())
}
fn install(root: &Path, path: &str, expected: &str, bytes: &[u8]) -> Result<String> {
    let file = safe_file(root, path)?;
    let mode = fs::symlink_metadata(&file)?.mode();
    ensure!(leaf(&fs::read(&file)?, mode) == expected, "stale content");
    let tmp = file.with_extension("engine-lab-part");
    let mut f = fs::File::create_new(&tmp)?;
    f.write_all(bytes)?;
    f.set_permissions(fs::Permissions::from_mode(mode & 0o777))?;
    f.sync_all()?;
    fs::rename(tmp, &file)?;
    let check = leaf(&fs::read(&file)?, fs::symlink_metadata(&file)?.mode());
    ensure!(check == leaf(bytes, mode), "post-write verification failed");
    Ok(check)
}
fn version(
    base: &Map,
    base_id: &str,
    store: &Path,
    edits: &BTreeMap<String, Vec<u8>>,
) -> Result<String> {
    let mut delta = BTreeMap::new();
    for (name, bytes) in edits {
        let before = base.get(name).context("unknown base path")?;
        let digest = sha(bytes);
        let file = safe_file(Path::new("base"), name)?;
        ensure!(
            leaf(&fs::read(&file)?, file.metadata()?.mode()) == *before,
            "stale base"
        );
        save(store, &digest, bytes)?;
        delta.insert(name, (before, digest));
    }
    let record = serde_json::to_vec(&(base_id, delta))?;
    let id = sha(&record);
    save(store, &id, &record)?;
    fs::File::open(store)?.sync_all()?;
    Ok(id)
}
fn apply(root: &Path, store: &Path, base_id: &str, id: &str) -> Result<Map> {
    ensure!(
        id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid version"
    );
    let data = fs::read(safe_file(store, id)?)?;
    ensure!(sha(&data) == id, "tampered version");
    let (expected, delta): (String, BTreeMap<String, (String, String)>) =
        serde_json::from_slice(&data)?;
    ensure!(expected == base_id, "wrong base");
    let mut results = Map::new();
    for (path, (before, digest)) in delta {
        let bytes = fs::read(safe_file(store, &digest)?)?;
        ensure!(sha(&bytes) == digest, "tampered blob");
        results.insert(path.clone(), install(root, &path, &before, &bytes)?);
    }
    Ok(results)
}

fn run() -> Result<Value> {
    let args = env::args().skip(1).collect::<Vec<_>>();
    let [action, count, seq] = args.as_slice() else {
        anyhow::bail!("action size sequence")
    };
    let base = Path::new("base");
    let store = Path::new("objects");
    let projection = Path::new("view");
    if action == "init" {
        let map = scan(base)?;
        let manifest = serde_json::to_vec(&map)?;
        fs::File::create_new("inventory")?.write_all(&manifest)?;
        return Ok(json!({"files":map.len(),"base":sha(&manifest)}));
    }
    let inventory = fs::read("inventory")?;
    let base_id = sha(&inventory);
    ensure!(env::var("PIN")? == base_id, "baseline proof mismatch");
    let original: Map = serde_json::from_slice(&inventory)?;
    let n: usize = count.parse()?;
    if action == "proof" {
        ensure!(scan(base)? == original, "base corrupted");
        return Ok(json!({"ok":true}));
    }
    if action == "hundred" {
        let start = Instant::now();
        let mut ids = std::collections::BTreeSet::new();
        for i in 0..100 {
            let mut bytes = fs::read(safe_file(base, DOC)?)?;
            bytes.extend(format!("\n// experiment {seq}-{i}\n").as_bytes());
            ids.insert(version(
                &original,
                &base_id,
                store,
                &BTreeMap::from([(DOC.to_owned(), bytes)]),
            )?);
        }
        ensure!(ids.len() == 100, "version collision");
        return Ok(json!({"ids":ids.len(),"version":start.elapsed().as_secs_f64()}));
    }

    if action == "trio" {
        let who = seq.get(..1).context("input")?;
        ensure!(
            matches!(who, "A" | "B" | "C")
                && seq.len() == 2
                && seq.ends_with(|c: char| c.is_ascii_digit()),
            "subject"
        );
        let output = std::path::PathBuf::from(format!("view-{who}"));
        let bytes = fs::read(format!("inputs/{who}.ts"))?;
        let mut expected = original.clone();
        let start = Instant::now();
        let persist;
        let export;
        if n == 0 {
            let result = install(&output, DOC, &original[DOC], &bytes)?;
            expected.insert(DOC.into(), result);
            persist = start.elapsed().as_secs_f64();
            export = 0.;
        } else {
            ensure!(n == 1, "variant");
            let id = pack::commit(
                &original,
                &base_id,
                seq,
                store,
                &BTreeMap::from([(DOC.to_owned(), bytes.clone())]),
            )?;
            persist = start.elapsed().as_secs_f64();
            let step = Instant::now();
            expected.extend(pack::export(&output, store, &base_id, seq, &id)?);
            export = step.elapsed().as_secs_f64();
        }
        let step = Instant::now();
        ensure!(
            fs::read(output.join(DOC))? == bytes && scan(&output)? == expected,
            "wrong projection"
        );
        return Ok(
            json!({"file":sha(&bytes),"persist":persist,"export":export,"verify":step.elapsed().as_secs_f64()}),
        );
    }
    if action == "export" {
        ensure!(matches!(seq.as_str(), "A" | "B" | "C"), "unknown subject");
        let bytes = fs::read(format!("inputs/{seq}.ts"))?;
        let id = version(
            &original,
            &base_id,
            store,
            &BTreeMap::from([(DOC.to_owned(), bytes.clone())]),
        )?;
        let mut expected = original;
        expected.extend(apply(projection, store, &base_id, &id)?);
        ensure!(
            fs::read(projection.join(DOC))? == bytes && scan(projection)? == expected,
            "foreign edits"
        );
        return Ok(json!({"version_id":id,"file":sha(&bytes)}));
    }
    ensure!(matches!(action.as_str(), "full" | "delta" | "pack"), "mode");
    let start = Instant::now();
    let edits = original
        .keys()
        .filter(|p| p.ends_with(".ts"))
        .take(n)
        .map(|name| -> Result<_> {
            let mut bytes = fs::read(safe_file(base, name)?)?;
            bytes.extend(format!("\n// experiment {seq} {count}\n").as_bytes());
            Ok((name.clone(), bytes))
        })
        .collect::<Result<BTreeMap<_, _>>>()?;
    ensure!(edits.len() == n && n <= 1000, "invalid size");
    let build = start.elapsed().as_secs_f64();
    let mut result = original.clone();
    let before = Instant::now();
    let write;
    let mut export = 0.;
    if action == "full" {
        for (path, bytes) in edits {
            let after = install(projection, &path, &original[&path], &bytes)?;
            result.insert(path, after);
        }
        write = before.elapsed().as_secs_f64();
    } else {
        let id = if action == "pack" {
            pack::commit(&original, &base_id, seq, store, &edits)?
        } else {
            version(&original, &base_id, store, &edits)?
        };
        write = before.elapsed().as_secs_f64();
        let at = Instant::now();
        result.extend(if action == "pack" {
            pack::export(projection, store, &base_id, seq, &id)?
        } else {
            apply(projection, store, &base_id, &id)?
        });
        export = at.elapsed().as_secs_f64();
    }
    let before = Instant::now();
    ensure!(scan(projection)? == result, "failed full projection check");
    Ok(
        json!({"build":build,"persist":write,"export":export,"verify":before.elapsed().as_secs_f64(),"result":sha(&serde_json::to_vec(&result)?)}),
    )
}

fn main() -> Result<()> {
    let start = Instant::now();
    let mut row = run()?;
    row["engine_revision"] = json!(4);
    row["total"] = json!(start.elapsed().as_secs_f64());
    let data = fs::read_to_string("/proc/self/io")?;
    for line in data.lines() {
        if let Some((k, v)) = line.split_once(": ") {
            row[k] = json!(v.parse::<u64>()?);
        }
    }
    println!("{row}");
    Ok(())
}
