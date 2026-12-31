use super::*;
use crate::{storage::git, Settings};
use std::time::{Duration, Instant};
use trees::Body;
mod delivery_trials;
mod documents;
mod projections;
fn body(text: &str) -> Body {
    Some((text.as_bytes().to_vec(), false))
}
fn author(name: &str) -> Author {
    Author {
        id: name.to_owned(),
        ..Default::default()
    }
}
fn setup() -> Result<(tempfile::TempDir, Node)> {
    let dir = tempfile::tempdir()?;
    let node = Node::open(Settings::testing(dir.path().to_owned(), "worktree"))?;
    Ok((dir, node))
}
const SOURCE: &str = "def price(x):\n    return x * 1 + 0\n";
const FILE: &str = "shop/price.py";
struct Lab {
    node: Node,
    source: PathBuf,
    _dir: tempfile::TempDir,
}
impl Lab {
    fn new(content: &str) -> Result<Self> {
        let (dir, node) = setup()?;
        Self::with_node(content, dir, node)
    }
    fn with_node(content: &str, dir: tempfile::TempDir, node: Node) -> Result<Self> {
        let source = node.root.join("imports/shop");
        fs::create_dir_all(&source)?;
        git(&node, &source, &["init", "-b", "main"])?;
        git(&node, &source, &["config", "core.autocrlf", "false"])?;
        git(
            &node,
            &source,
            &["config", "user.email", "lab@test.invalid"],
        )?;
        git(&node, &source, &["config", "user.name", "Lab"])?;
        fs::write(source.join("price.py"), content)?;
        git(&node, &source, &["add", "price.py"])?;
        git(&node, &source, &["commit", "-m", "first"])?;
        crate::storage::dispatch(
            &node,
            "workspace.create",
            &json!({"workspace_path":node.root.join("workspaces/space"),"workspace_id":"space"}),
        )?;
        Ok(Self {
            node,
            source,
            _dir: dir,
        })
    }
    fn task(&self, name: &str) -> PathBuf {
        self.node.root.join("tasks").join(name)
    }
    fn work(&self, name: &str) -> PathBuf {
        self.node.root.join("joint-work").join(name)
    }
    fn register(&self, name: &str, repositories: Value) -> Result<()> {
        crate::storage::dispatch(
            &self.node,
            "task.register",
            &json!({"task_id":name,"workspace_path":self.node.root.join("workspaces/space"),"repositories":repositories}),
        )?;
        crate::storage::dispatch(&self.node, "task.materialize", &json!({"task_id":name}))?;
        Ok(())
    }
    fn input(&self, name: &str, job: &str) -> Result<Value> {
        let path = self.task(name).join("shop");
        if !path.exists() {
            self.register(
                name,
                json!([{"relative":"shop","url":self.source,"ref":"main"}]),
            )?;
        }
        let repo = Repo {
            repository_id: Some("shop".into()),
            task_repository_id: format!("r{name}"),
            rel_path: "shop".into(),
            branch_name: "main".into(),
            base_commit_sha: git(&self.node, &path, &["rev-parse", "HEAD"])?,
            repo_url: self.source.to_string_lossy().to_string(),
        };
        let mut a = author(name);
        a.repositories = vec![repo];
        let inventory = trees::installed(&self.node, &a, &trees::anchor(&self.node, &a)?.0)?;
        Ok(
            json!({"job":job,"epoch":1,"workspace":"space","workspace_path":self.node.root.join("workspaces/space"),"repositories":a.repositories,"inventory":digest(&inventory),"input_id":"input","generation":1}),
        )
    }
    fn prepare(&self, name: &str, job: &str, rules: &[Value]) -> Result<()> {
        let mut value = self.input(name, job)?;
        value["rules"] = json!(rules);
        dispatch(&self.node, name, "prepare", &value)?;
        dispatch(
            &self.node,
            name,
            "bind",
            &json!({"job":job,"epoch":1,"session":format!("{name}{job}")}),
        )?;
        Ok(())
    }
    fn start(&self, names: &str) -> Result<()> {
        for ch in names.chars() {
            self.prepare(&ch.to_string(), "first", &[])?;
        }
        Ok(())
    }
    fn read(&self, name: &str, key: &str) -> Result<String> {
        Ok(fs::read_to_string(self.work(name).join(key))?)
    }
    fn write(&self, name: &str, key: &str, content: &str) -> Result<Value> {
        fs::write(self.work(name).join(key), content)?;
        Ok(json!({}))
    }
    fn edit(&self, name: &str, old: &str, new: &str) -> Result<Value> {
        let original = self.read(name, FILE)?;
        ensure!(original.contains(old), "Missing selection");
        fs::write(self.work(name).join(FILE), original.replacen(old, new, 1))?;
        Ok(json!({}))
    }
    fn cut(&self, name: &str) -> Result<Value> {
        self.checkpoint(name, true)
    }
    fn checkpoint(&self, name: &str, stop: bool) -> Result<Value> {
        let a = Author::lookup(&self.node, name)?;
        let mut cut = dispatch(
            &self.node,
            name,
            "checkpoint",
            &json!({"job":a.job,"epoch":a.epoch,"stop":stop}),
        )?;
        if stop && cut["status"] == "pending" && a.document.is_none() {
            let facts = self.facts(name)?;
            for (key, v) in facts.as_object().unwrap() {
                cut[key] = v.clone();
            }
        }
        Ok(cut)
    }
    fn facts(&self, name: &str) -> Result<Value> {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let v = dispatch(&self.node, name, "evidence", &Value::Null)?;
            if v["status"] != "pending" {
                return Ok(v);
            }
            ensure!(Instant::now() < deadline, "Evidence timed out");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[test]
#[ignore = "manual CPU throughput measurement"]
fn benchmark() {
    use rayon::prelude::*;
    use std::hint::black_box;
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(2)
        .build()
        .unwrap();
    let count = 20_000usize;
    let start = Instant::now();
    let done = pool.install(|| {
        (0..count)
            .into_par_iter()
            .map(|i| {
                let path = [
                    "timeout.ts",
                    "price.py",
                    "Quote.java",
                    "Price.cs",
                    "price.js",
                ][i % 5];
                let suffix = if matches!(i % 5, 2 | 3) { ";" } else { "" };
                let row = |expr: &str| format!("    return {expr}{suffix}\n");
                let result = syntax::merge(
                    path,
                    &row("amount - tax + 1"),
                    &row("(amount * 2) - tax + 1"),
                    &row("amount - (tax / 2) + 1"),
                )
                .unwrap();
                assert_eq!(black_box(result), row("(amount * 2) - (tax / 2) + 1"));
                1usize
            })
            .sum::<usize>()
    });
    let elapsed = start.elapsed().as_secs_f64();
    assert_eq!(done, count);
    println!("2 workers, {done} three-way merges, {} tree-sitter parses, {elapsed:.3} seconds, {:.0} merges/s, {:.0} parses/s",done*4,done as f64/elapsed,(done*4) as f64/elapsed);
}

#[cfg(target_os = "linux")]
#[test]
fn packed_initial_cut_stays_pinned_through_joint_edit_and_corruption() -> Result<()> {
    let Some(path) = std::env::var_os("TEST_XFS_ROOT") else {
        return Ok(());
    };
    let dir = tempfile::tempdir_in(path)?;
    let node = Node::open(Settings::testing(dir.path().to_owned(), "xfs_reflink"))?;
    let lab = Lab::with_node(SOURCE, dir, node)?;
    lab.register(
        "a",
        json!([{"relative":"shop","url":lab.source,"ref":"main"}]),
    )?;
    let repo = lab.task("a").join("shop");
    let head = git(&lab.node, &repo, &["rev-parse", "HEAD"])?;
    crate::disk::dispatch(
        &lab.node,
        "task.snapshot_create",
        &json!({"task_id":"a","workspace_id":"space","provider":"none","seed_initial":true}),
    )?;
    crate::disk::dispatch(
        &lab.node,
        "task.collaboration",
        &json!({"task_id":"a","action":"capture_initial","data":{"repositories":[{"task_repository_id":"ra","base_commit_sha":head,"rel_path":"shop"}],"snapshot_id":"one"}}),
    )?;
    lab.start("a")?;
    let a = Author::lookup(&lab.node, "a")?;
    let base = a.baseline(&lab.node)?;
    assert_eq!(lab.read("a", FILE)?, SOURCE);
    assert_eq!(trees::read(&lab.node, "a", base.get(FILE))?, body(SOURCE));
    let pinned = lab.node.root.join("node/joint/a").join(sha(SOURCE));
    assert!(!pinned.exists());
    fs::write(lab.work("a").join(FILE), "unexpected")?;
    assert_eq!(fs::read_to_string(repo.join("price.py"))?, SOURCE);
    trees::reset(&lab.node, &a, &base)?;
    assert_eq!(fs::read_to_string(lab.work("a").join(FILE))?, SOURCE);
    fs::write(
        lab.node.root.join("snapshots/blobs/a/initial.data"),
        "broken",
    )?;
    assert!(trees::reset(&lab.node, &a, &base).is_err());
    assert_eq!(fs::read_to_string(lab.work("a").join(FILE))?, SOURCE);
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn overlay_isolates_agents_and_private_delivery_and_rejects_corrupt_shared_bytes() -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let Some(root) = std::env::var_os("TEST_XFS_ROOT") else {
        return Ok(());
    };
    let dir = tempfile::tempdir_in(root)?;
    let node = Node::open(Settings::testing(dir.path().to_owned(), "xfs_reflink"))?;
    let lab = Lab::with_node(SOURCE, dir, node)?;
    // Keep an unauthorized branch and object in the host source and in the
    // bare repository cache. The private task Git must expose only the
    // authorized base tree, never these unrelated objects.
    let authorized = git(&lab.node, &lab.source, &["rev-parse", "HEAD"])?;
    git(
        &lab.node,
        &lab.source,
        &["checkout", "-q", "-b", "unauthorized"],
    )?;
    fs::write(lab.source.join("private.txt"), "not authorized\n")?;
    git(&lab.node, &lab.source, &["add", "private.txt"])?;
    git(
        &lab.node,
        &lab.source,
        &["commit", "-q", "-m", "unauthorized"],
    )?;
    let unauthorized = git(&lab.node, &lab.source, &["rev-parse", "HEAD"])?;
    let unauthorized_blob = git(&lab.node, &lab.source, &["rev-parse", "HEAD:private.txt"])?;
    assert_ne!(unauthorized, authorized);
    git(&lab.node, &lab.source, &["checkout", "-q", "main"])?;
    assert_eq!(
        git(&lab.node, &lab.source, &["rev-parse", "HEAD"])?,
        authorized
    );
    assert!(!lab.source.join("private.txt").exists());
    let request = lab.input("b", "warm")?;
    let count = lab.node.list("overlay")?.len();
    let _: crate::protocol::Command = serde_json::from_value(json!({
        "op": "task.joint",
        "params": {"task_id":"b", "action":"prime", "data":request}
    }))?;
    dispatch(&lab.node, "b", "prime", &request)?;
    assert_eq!(count, lab.node.list("overlay")?.len());
    assert!(lab.node.get(AUTHOR, "b")?.is_none());
    let mut forged = request;
    forged["workspace"] = json!("unrelated");
    assert!(dispatch(&lab.node, "b", "prime", &forged).is_err());
    lab.start("a")?;
    lab.start("b")?;
    let a = Author::lookup(&lab.node, "a")?;
    let b = Author::lookup(&lab.node, "b")?;
    assert_eq!(a.base, b.base);
    assert_eq!(lab.node.list("joint.anchor")?.len(), 1);
    let views = lab.node.list("overlay")?;
    assert_eq!(views.len(), 4);
    assert_eq!(
        views
            .iter()
            .map(|(_, v)| v["lowers"].as_array().unwrap()[0].as_str().unwrap())
            .collect::<Set<_>>()
            .len(),
        2
    );
    let a_shop = lab.work("a").join("shop");
    let b_shop = lab.work("b").join("shop");
    let a_git = a_shop.join(".git");
    let b_git = b_shop.join(".git");
    for name in ["a", "b"] {
        let task_git = lab.task(name).join("shop/.git");
        assert!(
            task_git.symlink_metadata()?.file_type().is_file(),
            "{name}: task checkout keeps its host worktree .git pointer"
        );
    }
    let scope = trees::chain::scope_key(&a);
    assert_eq!(scope, trees::chain::scope_key(&b));
    let template = lab.node.root.join("node/git-index").join(digest(&(
        "git-template-v1",
        &scope,
        &a.base,
        &a.repositories[0].rel_path,
    )));
    let upper = |name: &str| -> PathBuf {
        lab.node
            .root
            .join("node/views")
            .join(sha(format!("joint-work/{name}")))
            .join("upper")
    };
    let a_upper_git = upper("a").join("shop/.git");
    let b_upper_git = upper("b").join("shop/.git");
    for (task, shop, git_dir, upper_git) in [
        ("a", &a_shop, &a_git, &a_upper_git),
        ("b", &b_shop, &b_git, &b_upper_git),
    ] {
        assert!(
            git_dir.symlink_metadata()?.file_type().is_dir(),
            "{task}: private Git must be a real directory, not a worktree .git file"
        );
        assert!(
            upper_git.symlink_metadata()?.file_type().is_dir(),
            "{task}: private Git must live in its own overlay upper"
        );
        assert_eq!(
            git(&lab.node, shop, &["rev-parse", "--is-inside-work-tree"])?,
            "true"
        );
        let head = git(&lab.node, shop, &["rev-parse", "HEAD"])?;
        assert_ne!(head, authorized, "{task}: host commit must not be reused");
        assert_ne!(
            head, unauthorized,
            "{task}: unauthorized commit must not be reused"
        );
        assert_eq!(
            git(&lab.node, shop, &["rev-list", "--all", "--count"])?,
            "1"
        );
        assert_eq!(
            git(&lab.node, shop, &["log", "-1", "--format=%s"])?,
            "Workspace input"
        );
        assert_eq!(
            git(&lab.node, shop, &["for-each-ref", "--format=%(refname)"])?,
            "refs/heads/task"
        );
        assert_eq!(git(&lab.node, shop, &["remote"])?, "");
        assert_eq!(git(&lab.node, shop, &["ls-files"])?, "price.py");
        assert_eq!(git(&lab.node, shop, &["status", "--porcelain"])?, "");
        assert!(!git_dir.join("objects/info/alternates").exists());
        let hooks = git_dir.join("hooks");
        if hooks.is_dir() {
            for hook in fs::read_dir(&hooks)? {
                let hook = hook?;
                assert!(
                    !hook.file_type()?.is_file(),
                    "{task}: private Git must not include host hooks"
                );
            }
        }
        assert!(git(
            &lab.node,
            shop,
            &["cat-file", "-e", &format!("{unauthorized}^{{commit}}")]
        )
        .is_err());
        assert!(git(&lab.node, shop, &["cat-file", "-e", &unauthorized_blob]).is_err());
        for name in ["HEAD", "config", "index"] {
            let meta = fs::symlink_metadata(upper_git.join(name))?;
            assert!(
                meta.is_file() && meta.nlink() == 1,
                "{task}: private {name} must be a private file, not a hardlink"
            );
            let seed = fs::symlink_metadata(template.join(name))?;
            assert_ne!(
                meta.ino(),
                seed.ino(),
                "{task}: private {name} must be cloned, not shared"
            );
        }
    }
    assert_ne!(
        fs::symlink_metadata(&a_upper_git)?.ino(),
        fs::symlink_metadata(&b_upper_git)?.ino(),
        "each task must own a separate private Git upper"
    );
    // Private Git changes stay in one task: they must not reach the peer's
    // private repository, the shared template or the shared lower layer.
    let template_config = fs::read(template.join("config"))?;
    let b_config = fs::read(b_git.join("config"))?;
    let b_head = git(&lab.node, &b_shop, &["rev-parse", "HEAD"])?;
    fs::write(a_git.join("private-marker"), "private-a\n")?;
    git(&lab.node, &a_shop, &["config", "user.name", "Private A"])?;
    let tree = git(&lab.node, &a_shop, &["rev-parse", "HEAD^{tree}"])?;
    let private_commit = git(
        &lab.node,
        &a_shop,
        &[
            "-c",
            "user.name=Private A",
            "-c",
            "user.email=private@example.invalid",
            "commit-tree",
            &tree,
            "-m",
            "private a",
        ],
    )?;
    git(
        &lab.node,
        &a_shop,
        &["update-ref", "refs/heads/private", &private_commit],
    )?;
    assert_eq!(
        fs::read_to_string(a_git.join("private-marker"))?,
        "private-a\n"
    );
    assert!(!b_git.join("private-marker").exists());
    assert!(!template.join("private-marker").exists());
    assert!(!template.join("refs/heads/private").exists());
    assert_eq!(fs::read(b_git.join("config"))?, b_config);
    assert_eq!(fs::read(template.join("config"))?, template_config);
    assert_eq!(git(&lab.node, &b_shop, &["rev-parse", "HEAD"])?, b_head);
    assert_eq!(
        git(&lab.node, &b_shop, &["rev-list", "--all", "--count"])?,
        "1"
    );
    assert!(git(&lab.node, &b_shop, &["cat-file", "-e", &private_commit]).is_err());
    assert_eq!(git(&lab.node, &b_shop, &["status", "--porcelain"])?, "");
    fs::write(lab.work("a").join(FILE), "untrusted")?;
    fs::write(lab.task("a").join(FILE), "own")?;
    assert_eq!(fs::read_to_string(lab.work("b").join(FILE))?, SOURCE);
    assert_eq!(fs::read_to_string(lab.task("b").join(FILE))?, SOURCE);
    assert_eq!(fs::read_to_string(lab.task("a").join(FILE))?, "own");
    let base = a.baseline(&lab.node)?;
    let chain =
        trees::chain::chain_record(&lab.node, &scope, &a.base)?.context("missing layer chain")?;
    let layer = chain.layers.last().context("missing base layer")?;
    assert_eq!(
        layer,
        &digest(&("base-v1", &scope, &a.base)),
        "new base layers use scope + logical_root identity"
    );
    for name in ["a", "b"] {
        assert_eq!(
            crate::overlay::view_lowers(&lab.node, &lab.work(name))?,
            vec![format!("node/layers/{layer}/tree")],
            "{name}: view must mount the real shared base layer"
        );
    }
    let lower_tree = lab.node.root.join("node/layers").join(layer).join("tree");
    assert_eq!(fs::read_to_string(lower_tree.join(FILE))?, SOURCE);
    assert!(!lower_tree.join("shop/.git").exists());
    for entry in walkdir::WalkDir::new(&lower_tree)
        .follow_links(false)
        .min_depth(1)
    {
        let entry = entry?;
        assert_ne!(
            entry.file_name().to_str(),
            Some(".git"),
            "shared lower must not contain private Git metadata"
        );
    }
    let shared = lower_tree.join(FILE);
    assert_eq!(fs::read_to_string(&shared)?, SOURCE);
    crate::overlay::recover(&lab.node)?;
    fs::write(shared, SOURCE.replace("* 1", "* 9"))?;
    assert!(crate::overlay::recover(&lab.node).is_err());
    assert!(trees::reset(&lab.node, &a, &base).is_err());
    assert_eq!(fs::read_to_string(lab.work("a").join(FILE))?, "untrusted");
    release(&lab.node, "a")?;
    assert!(!lab.work("a").exists());
    assert!(!a_git.exists());
    assert!(!a_upper_git.exists());
    assert!(lab.work("b").exists());
    assert_eq!(fs::read(template.join("config"))?, template_config);
    assert_eq!(git(&lab.node, &b_shop, &["rev-parse", "HEAD"])?, b_head);
    assert_eq!(fs::read(b_git.join("config"))?, b_config);
    assert!(!b_git.join("private-marker").exists());
    assert!(git(&lab.node, &b_shop, &["cat-file", "-e", &private_commit]).is_err());
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn private_git_templates_do_not_reuse_across_scopes_with_same_tree() -> Result<()> {
    let Some(root) = std::env::var_os("TEST_XFS_ROOT") else {
        return Ok(());
    };
    let dir = tempfile::tempdir_in(root)?;
    let node = Node::open(Settings::testing(dir.path().to_owned(), "xfs_reflink"))?;
    let lab = Lab::with_node(SOURCE, dir, node)?;
    lab.start("a")?;
    let a = Author::lookup(&lab.node, "a")?;
    let base = a.baseline(&lab.node)?;
    let scope_a = trees::chain::scope_key(&a);
    let b = Author {
        id: "a".into(),
        workspace: a.workspace.clone(),
        repositories: a.repositories.clone(),
        document: Some("notes.md".into()),
        ..Default::default()
    };
    let scope_b = trees::chain::scope_key(&b);
    assert_ne!(scope_a, scope_b);
    trees::layers::publish_chain(&lab.node, &b, &base, &a.base)?;
    let indexes = || -> Result<Vec<String>> {
        let dir = lab.node.root.join("node/git-index");
        if !dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut rows = Vec::new();
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if entry.path().is_dir() {
                rows.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
        rows.sort();
        Ok(rows)
    };
    let before = indexes()?;
    assert_eq!(before.len(), 1, "task a primed one scoped template");
    let b_for_git = Author {
        id: "a".into(),
        workspace: b.workspace.clone(),
        repositories: b.repositories.clone(),
        document: b.document.clone(),
        ..Default::default()
    };
    assert_eq!(trees::chain::scope_key(&b_for_git), scope_b);
    super::private_git::prime(&lab.node, &b_for_git, &a.base, &a.links)?;
    let after = indexes()?;
    assert_eq!(
        after.len(),
        2,
        "cross-scope private Git template must be separate"
    );
    let rel = &a.repositories[0].rel_path;
    let template_a = lab.node.root.join("node/git-index").join(digest(&(
        "git-template-v1",
        &scope_a,
        &a.base,
        rel,
    )));
    let template_b = lab.node.root.join("node/git-index").join(digest(&(
        "git-template-v1",
        &scope_b,
        &a.base,
        rel,
    )));
    assert!(template_a.is_dir() && template_b.is_dir());
    assert_ne!(template_a, template_b);
    assert!(after.contains(
        &template_b
            .file_name()
            .context("template name")?
            .to_string_lossy()
            .into_owned()
    ));
    Ok(())
}

#[test]
fn provider_can_start_before_registration_but_never_read_a_different_ref() -> Result<()> {
    let lab = Lab::new(SOURCE)?;
    let mut request = lab.input("a", "first")?;
    request["repositories"][0]["task_repository_id"] = json!("rb");
    request["repositories"][0]["base_commit_sha"] = json!("");
    let cmd = |action: &str, p: &Value| dispatch(&lab.node, "b", action, p);
    assert!(lab.node.get("tasks", "b")?.is_none());
    cmd("reserve", &request)?;
    let sid = json!({"job":"first","epoch":1,"session":"early"});
    cmd("hold", &sid)?;
    assert!(cmd("bind", &sid).is_err());
    let data = lab.input("b", "first")?;
    let mut changed = data.clone();
    changed["repositories"][0]["task_repository_id"] = json!("another");
    assert!(cmd("prepare", &changed).is_err());
    changed = data.clone();
    changed["repositories"][0]["branch_name"] = json!("other");
    assert!(cmd("prepare", &changed).is_err());
    cmd("prepare", &data)?;
    cmd("bind", &sid)?;
    assert_eq!(lab.read("b", FILE)?, SOURCE);
    Ok(())
}

#[test]
fn withdrawing_empty_launch_revokes_session() -> Result<()> {
    let lab = Lab::new(SOURCE)?;
    let input = lab.input("a", "job")?;
    dispatch(&lab.node, "a", "reserve", &input)?;
    dispatch(
        &lab.node,
        "a",
        "hold",
        &json!({"job":"job","epoch":1,"session":"waiting"}),
    )?;
    dispatch(&lab.node, "a", "withdraw", &json!({}))?;
    assert!(lab.node.get(SESSION, "waiting")?.is_none());
    assert!(dispatch(
        &lab.node,
        "a",
        "hold",
        &json!({"job":"job","epoch":1,"session":"waiting"})
    )
    .is_err());
    Ok(())
}

#[test]
fn checkpoint_filters_only_untracked_build_outputs_inside_repositories() -> Result<()> {
    let lab = Lab::new(SOURCE)?;
    fs::create_dir(lab.source.join("build"))?;
    fs::write(lab.source.join("build/contract.py"), "version=1\n")?;
    git(&lab.node, &lab.source, &["add", "-f", "build/contract.py"])?;
    git(
        &lab.node,
        &lab.source,
        &["commit", "-m", "tracked contract"],
    )?;
    lab.start("a")?;
    let work = lab.work("a");
    fs::create_dir(work.join("shop/__pycache__"))?;
    fs::write(work.join("shop/__pycache__/client.pyc"), "generated")?;
    fs::write(work.join("shop/out.class"), "ignored")?;
    fs::write(work.join("shop/build/contract.py"), "version=2\n")?;
    fs::write(work.join("shop/build/temp.txt"), "local")?;
    fs::write(work.join("shop/README.md"), "test\n")?;
    lab.checkpoint("a", false)?;
    let a = Author::lookup(&lab.node, "a")?;
    assert_eq!(a.delta.len(), 2);
    assert!(a.delta.contains_key("shop/build/contract.py"));
    assert!(a.delta.contains_key("shop/README.md"));
    assert!(!lab.task("a").join("shop/out.class").exists());
    fs::write(work.join("outside.pyc"), "outside")?;
    assert!(lab.checkpoint("a", false).is_err());
    Ok(())
}

#[test]
fn checkpoint_seals_direct_agent_writes_without_tool_interception() -> Result<()> {
    let lab = Lab::new(SOURCE)?;
    lab.start("a")?;

    // A native Agent can use Edit, Bash, Python or any other configured tool.
    // The platform observes the resulting task worktree at the checkpoint and
    // seals the complete write set without requiring a plugin callback.
    fs::write(
        lab.work("a").join(FILE),
        "def price(x):\n    return x * 2 + 1\n",
    )?;
    fs::write(lab.work("a").join("shop/README.md"), "native write\n")?;

    dispatch(
        &lab.node,
        "a",
        "checkpoint",
        &json!({"job":"first","epoch":1,"stop":false}),
    )?;
    let author = Author::lookup(&lab.node, "a")?;
    assert!(author.delta.contains_key(FILE));
    assert!(author.delta.contains_key("shop/README.md"));

    // A file outside every bound repository is rejected before the sealed
    // revision advances, which keeps independent delivery uncontaminated.
    fs::write(lab.work("a").join("outside.txt"), "must be rejected\n")?;
    assert!(dispatch(
        &lab.node,
        "a",
        "checkpoint",
        &json!({"job":"first","epoch":1,"stop":false}),
    )
    .is_err());
    let unchanged = Author::lookup(&lab.node, "a")?;
    assert_eq!(unchanged.head, author.head);
    assert_eq!(unchanged.delta, author.delta);
    Ok(())
}

#[test]
fn independent_caller_can_ship_while_two_peers_dispute_a_method() -> Result<()> {
    let src =
        "def price(x):\n    a = 1\n    b = 1\n    return x*a+b\n\ndef rpc(n):\n    return n\n";
    let lab = Lab::new(src)?;
    lab.start("abs")?;
    lab.edit("a", "a = 1\n    b = 1", "a = 2\n    b = 2")?;
    lab.edit("b", "a = 1\n    b = 1", "a = 3\n    b = 3")?;
    lab.edit("s", "return n", "return str(n)")?;
    lab.cut("a")?;
    let issue = lab.cut("b")?;
    let conflicts = issue["disputes"].as_array().context("Missing disputes")?;
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0]["ranges"], json!([[1, 3]]));
    let short = lab.cut("s")?;
    assert_eq!(short["status"], "verified");
    assert_eq!(short["disputes"], json!([]));
    assert!(short["runs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["label"] == "pairwise"));
    Ok(())
}

#[test]
fn stacked_child_reads_parent_snapshot_and_keeps_an_independent_delta() -> Result<()> {
    let source = "def price(x):\n    rate = 1\n    fee = 0\n    taxed = x * rate\n    adjusted = taxed + fee\n    return adjusted\n";
    let lab = Lab::new(source)?;
    lab.prepare("a", "a1", &[])?;
    lab.edit("a", "rate = 1", "rate = 2")?;
    lab.write("a", "shop/README.md", "parent revision 1\n")?;
    lab.cut("a")?;

    lab.prepare("b", "b1", &[])?;
    assert_eq!(lab.read("b", FILE)?, source);
    lab.edit("b", "return adjusted", "return max(0, adjusted)")?;
    lab.cut("b")?;
    lab.prepare("a", "a2", &[])?;
    lab.write("a", "shop/README.md", "stable parent\n")?;
    lab.cut("a")?;

    lab.prepare("b", "b2", &[])?;
    let b = Author::lookup(&lab.node, "b")?;
    let pinned = b.stacked_parent.as_ref().context("missing parent")?;
    assert_eq!(pinned.task, "a");
    assert_eq!(pinned.head, Author::lookup(&lab.node, "a")?.head);
    assert_eq!(lab.read("b", "shop/README.md")?, "stable parent\n");
    let parent = source.replace("rate = 1", "rate = 2");
    assert!(lab.read("b", FILE)?.contains("rate = 2"));
    lab.edit("b", "max(0, adjusted)", "max(1, adjusted)")?;
    lab.cut("b")?;
    assert_eq!(lab.read("a", FILE)?, parent);
    let b = Author::lookup(&lab.node, "b")?;
    assert_eq!(b.delta.len(), 1);
    let own = source.replace("return adjusted", "return max(1, adjusted)");
    assert_eq!(fs::read_to_string(lab.task("b").join(FILE))?, own);
    assert_eq!(lab.read("b", FILE)?, own.replace("rate = 1", "rate = 2"));
    Ok(())
}

#[test]
fn parent_keeps_last_seal_during_another_turn_then_withdraws() -> Result<()> {
    let src="def price(x):\n    rate = 1\n    fee = 0\n    taxed = x * rate\n    adjusted = taxed + fee\n    return adjusted\n";
    let lab = Lab::new(src)?;
    lab.start("ab")?;
    lab.edit("a", "rate = 1", "rate = 2")?;
    lab.write("a", "shop/contract.md", "new contract\n")?;
    lab.cut("a")?;
    lab.edit("b", "return adjusted", "return abs(adjusted)")?;
    lab.cut("b")?;
    lab.prepare("a", "a2", &[])?;
    lab.edit("a", "rate = 2", "rate = 3")?;
    lab.prepare("b", "b2", &[])?;
    assert!(lab.read("b", FILE)?.contains("rate = 2"));
    lab.cut("b")?;
    lab.prepare("b", "b3", &[])?;
    assert!(lab.read("b", FILE)?.contains("rate = 2"));
    lab.cut("a")?;
    assert!(lab.read("b", FILE)?.contains("rate = 2"));
    lab.cut("b")?;
    lab.prepare("b", "b4", &[])?;
    assert!(lab.read("b", FILE)?.contains("rate = 3"));
    lab.cut("b")?;
    dispatch(&lab.node, "a", "withdraw", &json!({}))?;
    lab.prepare("b", "b5", &[])?;
    assert!(lab.read("b", FILE)?.contains("rate = 1"));
    assert!(lab.read("b", FILE)?.contains("abs(adjusted)"));
    assert!(!lab.work("b").join("shop/contract.md").exists());
    Ok(())
}
#[test]
fn cross_file_provider_and_short_receipt_guard() -> Result<()> {
    let lab = Lab::new(SOURCE)?;
    lab.start("ab")?;
    lab.write(
        "b",
        "shop/caller.py",
        "from discount import discount\nresult = discount(23)\n",
    )?;
    lab.cut("b")?;
    lab.write(
        "a",
        "shop/discount.py",
        "def discount(x):\n    return int(x)\n",
    )?;
    lab.cut("a")?;
    let mut input = lab.input("b", "b2")?;
    input["receiving"] = json!(["a"]);
    dispatch(&lab.node, "b", "prepare", &input)?;
    assert!(Author::lookup(&lab.node, "b")?.stacked_parent.is_none());
    lab.cut("b")?;
    let facts = lab.facts("b")?;
    assert_eq!(facts["verification"][0]["status"], "skipped");
    lab.prepare("b", "b3", &[])?;
    assert!(lab.work("b").join("shop/discount.py").exists());
    lab.cut("b")?;
    let plan = Author::lookup(&lab.node, "b")?.review_plan(&lab.node)?;
    dispatch(
        &lab.node,
        "b",
        "stack",
        &json!({"parent":null,"version":plan.key}),
    )?;
    lab.prepare("b", "b4", &[])?;
    assert!(!lab.work("b").join("shop/discount.py").exists());
    Ok(())
}

#[test]
fn cancelled_parent_does_not_leak_into_next_checkout() -> Result<()> {
    let lab = Lab::new(SOURCE)?;
    lab.start("ab")?;
    lab.write(
        "b",
        "shop/subtotal.py",
        "from discount import coupon\nvalue = coupon(5)\n",
    )?;
    lab.cut("b")?;
    lab.write(
        "a",
        "shop/discount.py",
        "def coupon(n):\n    return n - 1\n",
    )?;
    lab.cut("a")?;
    lab.prepare("b", "b2", &[])?;
    assert!(lab.work("b").join("shop/discount.py").exists());
    lab.cut("b")?;
    lab.prepare("a", "a2", &[])?;
    let a = Author::lookup(&lab.node, "a")?;
    dispatch(
        &lab.node,
        "a",
        "checkpoint",
        &json!({"job":a.job,"epoch":a.epoch,"stop":true,"cancel":true}),
    )?;
    assert_eq!(lab.facts("b")?["path_a"]["stack"]["reason"], "withdrawn");
    lab.prepare("b", "b3", &[])?;
    assert!(!lab.work("b").join("shop/discount.py").exists());
    assert!(lab.work("b").join("shop/subtotal.py").exists());
    Ok(())
}

#[test]
fn unrelated_python_module_is_not_a_parent_even_when_a_local_fallback_has_the_same_name(
) -> Result<()> {
    let lab = Lab::new(SOURCE)?;
    lab.start("abc")?;
    lab.write("b","shop/consume.py", "try:\n    from .frames import cost\nexcept ImportError:\n    def cost(n):\n        return n+1\nvalue=cost(8)\n")?;
    lab.cut("b")?;
    lab.write("c", "shop/elsewhere.py", "def cost(n):\n    return n*10\n")?;
    lab.cut("c")?;
    assert_eq!(
        Author::lookup(&lab.node, "b")?
            .review_plan(&lab.node)?
            .members
            .len(),
        1
    );
    lab.write("a", "shop/frames.py", "def cost(n):\n    return n+1\n")?;
    lab.cut("a")?;
    lab.prepare("b", "b2", &[])?;
    assert!(lab.work("b").join("shop/frames.py").exists());
    assert!(!lab.work("b").join("shop/elsewhere.py").exists());
    Ok(())
}

#[test]
fn callable_scope_ignores_class_and_other_overloads() -> Result<()> {
    let src = "class A { int fee(int x){ return x+1; } int fee(){ return 2; } }";
    let a = src.replace("x+1", "x+3");
    assert!(!syntax::same_callable(
        "A.java",
        src,
        &a,
        &src.replace("return 2", "return 3")
    )?);
    assert!(syntax::same_callable(
        "A.java",
        src,
        &a,
        &src.replace("return x", "return 2*x")
    )?);
    let py =
        "class A:\n    def fee(self):\n        return 1\n    def tax(self):\n        return 2\n";
    assert!(!syntax::same_callable(
        "a.py",
        py,
        &py.replace('1', "3"),
        &py.replace('2', "4")
    )?);
    Ok(())
}
