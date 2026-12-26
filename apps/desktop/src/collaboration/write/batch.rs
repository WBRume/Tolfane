//! A single verified group of Git objects and checkout attributes. Release
//! the buffer before the next group. File journals are still durable per path.
use super::*;

#[derive(Default)]
pub struct Batch {
    data: HashMap<String, Vec<u8>>,
    forms: BTreeMap<String, Option<bool>>,
}
impl Batch {
    pub fn limit(rows: &[Change]) -> usize {
        let mut size = 0;
        for (i, r) in rows.iter().enumerate() {
            let attr = |c: &Change| c.name.rsplit('/').next() == Some(".gitattributes");
            size += r.local["size"].as_u64().unwrap_or(0) + r.cloud["size"].as_u64().unwrap_or(0);
            if i > 0
                && (size > 16 * 1024 * 1024
                    || i >= 1024
                    || r.key != rows[0].key
                    || attr(r)
                    || attr(&rows[0]))
            {
                return i;
            }
        }
        rows.len()
    }
    pub fn prepare(objects: &objects::Objects, root: &Path, rows: &[Change]) -> Result<Self> {
        let _span = metrics::phase("checkout_batch");
        let keys = rows
            .iter()
            .flat_map(|r| [&r.local, &r.cloud])
            .filter_map(|v| v["sha256"].as_str())
            .collect::<Vec<_>>();
        let data = objects.verified(&keys)?;
        let mut forms = BTreeMap::new();
        let mut input = Vec::new();
        for row in rows {
            if row.cloud.is_object() && row.cloud["mode"] != "120000" {
                input.extend_from_slice(scan::safe(&row.name)?.as_bytes());
                input.push(0);
            }
        }
        if !input.is_empty() {
            let attr = String::from_utf8(raw(
                root,
                &["check-attr", "-z", "--stdin", "text", "eol"],
                &[],
                Some(&input),
            )?)?;
            let auto = git(root, &["config", "--get", "core.autocrlf"])
                .unwrap_or_default()
                .to_lowercase();
            let mut values = attr.split_terminator('\0');
            for name in std::str::from_utf8(&input)?.split_terminator('\0') {
                ensure!(
                    values.next() == Some(name) && values.next() == Some("text"),
                    "Invalid Git attributes"
                );
                let text = values.next().context("Missing text attribute")?;
                ensure!(
                    values.next() == Some(name) && values.next() == Some("eol"),
                    "Invalid Git attributes"
                );
                let eol = values.next().context("Missing eol attribute")?;
                let convert = matches!(text, "auto" | "set")
                    || text == "unspecified" && matches!(auto.as_str(), "true" | "input");
                forms.insert(
                    name.into(),
                    convert.then_some(eol == "crlf" || eol != "lf" && auto == "true"),
                );
            }
            ensure!(values.next().is_none(), "Unexpected Git attributes");
        }
        Ok(Self { data, forms })
    }
    pub fn get(&self, key: &str) -> Result<&[u8]> {
        Ok(self
            .data
            .get(key)
            .context("LOCAL_CONTENT_OBJECT_MISSING")?
            .as_slice())
    }
    pub fn form(&self, name: &str) -> Result<Option<bool>> {
        self.forms
            .get(name)
            .copied()
            .context("Missing checkout policy")
    }
}

pub fn journal(dir: &Path, op: &str, key: &str, name: &str) -> Result<PathBuf> {
    child(
        dir,
        &format!(
            "operations/{}/{}.json",
            identifier(op)?,
            sha(format!("{key}:{name}"))
        ),
    )
}

// A crash can occur between a completed file journal and publication of
// the binding. Only journals matching the exact recorded intent count.
pub fn recover(dir: &Path, b: &mut Value) -> Result<()> {
    let Some(intent) = b.as_object_mut().and_then(|map| map.remove("writing")) else {
        return Ok(());
    };
    let op = identifier(s(&intent["op"]))?;
    for row in arr(&intent["rows"]) {
        let key = s(&row[0]);
        let name = scan::safe(s(&row[1]))?;
        let p = journal(dir, op, key, name)?;
        if !p.try_exists()? {
            continue;
        }
        let v = read(p)?;
        ensure!(
            v["root"] == repo(b, key)["local_worktree_path"]
                && v["relative"] == name
                && v["task_repository_id"] == key
                && same(&v["expected"], &row[2])
                && same(&v["target"], &row[3]),
            "COLLABORATION_OPERATION_ID_CONFLICT"
        );
        if v["state"] == "SUCCEEDED" {
            b["applied"][format!("{key}:{name}")] = row[3].clone();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupted_install_only_accepts_matching_completed_files() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let target = json!({"mode":"100644","sha256":"new","content_sha256":"new"});
        let intent = json!({"op":"install","rows":[["r","a",null,target],["r","b",null,target],["r","c",null,target]]});
        let mut b = json!({"repositories":[{"task_repository_id":"r","local_worktree_path":dir}],"writing":intent});
        for (name, state) in [("a", "SUCCEEDED"), ("b", "STAGED")] {
            save(
                journal(dir, "install", "r", name)?,
                &json!({"task_repository_id":"r","root":dir,"relative":name,"state":state,"expected":null,"target":target}),
            )?;
        }
        recover(dir, &mut b)?;
        recover(dir, &mut b)?;
        assert_eq!(b["applied"], json!({"r:a":target}));
        b["writing"] = intent;
        b["writing"]["rows"][0][3]["content_sha256"] = json!("different");
        assert!(recover(dir, &mut b).is_err());
        Ok(())
    }
}
