//! OpenCode tool transactions. An Edit can be retargeted only if we can undo
//! both edits independently. A script can be repinned before execution, never
//! retried or inferred from its command text after the fact.
use super::*;
use compose::{text, Layers};
use trees::Body;

const STALE: &str =
    "SOURCE_CHANGED: read the latest joint source before editing; no changes were published";
pub(super) fn relative(root: &Path, argument: &str) -> Result<String> {
    if argument.is_empty() || argument == "." {
        return Ok(".".into());
    }
    let path = root.join(argument);
    let suffix = path
        .strip_prefix(root)?
        .to_str()
        .context("Invalid tool path")?;
    if suffix.is_empty() {
        return Ok(".".into());
    }
    let name = if cfg!(windows) {
        suffix.replace('\\', "/")
    } else {
        suffix.to_owned()
    };
    trees::check(&name)?;
    child(root, &name)?;
    Ok(name)
}
fn pin(node: &Node, a: &mut Author, plan: &Plan, base: &Inventory) -> Result<Inventory> {
    let current = trees::inventory(base, &a.view);
    ensure!(
        trees::scan(node, a, None)? == current,
        "Unsealed workspace changes"
    );
    let layers = compose::layers(node, &plan.members, a, base, false)?;
    review::check_view(a, &layers)?;
    let target = compose::view(node, a, base, &layers)?;
    if target == a.view {
        return Ok(current);
    }
    let next = trees::inventory(base, &target);
    if let Err(err) = trees::update(node, a, &current, &next) {
        trees::reset(node, a, base)?;
        return Err(err);
    }
    a.view = target;
    a.save(node)?;
    Ok(next)
}
fn rebase(path: &str, old: &Body, current: &Body, edited: &Body) -> Result<(Body, usize)> {
    let mode = old.as_ref().context(STALE)?.1;
    ensure!(
        [current, edited]
            .iter()
            .all(|b| b.as_ref().is_some_and(|v| v.1 == mode)),
        STALE
    );
    let (result, index) = syntax::rebase(
        path,
        text(old).context(STALE)?,
        text(current).context(STALE)?,
        text(edited).context(STALE)?,
    )
    .context(STALE)?;
    Ok((Some((result.into_bytes(), mode)), index))
}
fn retarget(
    node: &Node,
    a: &Author,
    base: &Inventory,
    call: &mut Call,
    args: &Value,
) -> Result<Value> {
    let path = &call.path;
    let source = trees::entry(base, &a.view, path);
    let seen = a.seen.get(path);
    let previous = seen.and_then(|s| s.entry.as_ref());
    let old = args["oldString"].as_str().unwrap_or_default();
    let quoted = call.tool == "edit"
        && !old.trim().is_empty()
        && seen.and_then(|s| s.independent.as_ref()) == Some(&digest(&(&a.head, old.trim())))
        && text(&trees::read(node, &a.id, source)?).is_some_and(|t| !t.contains(old));
    if !quoted && previous == source {
        return Ok(Value::Null);
    }
    ensure!(call.tool == "edit" && seen.is_some(), STALE);
    let original = if quoted {
        trees::entry(base, &a.delta, path)
    } else {
        previous
    };
    let before = trees::read(node, &a.id, original)?;
    let now = trees::read(node, &a.id, source)?;
    let raw = text(&before).context(STALE)?;
    let latest = text(&now).context(STALE)?;
    call.previous = original.cloned();
    if args["oldString"].is_null() && args["newString"].is_null() {
        syntax::pair(path, raw, latest).context(STALE)?;
        return Ok(Value::Null);
    }
    ensure!(
        !old.is_empty() && args["replaceAll"] != true && raw.matches(old).count() == 1,
        STALE
    );
    let edited = Some((
        raw.replacen(old, field(args, "newString")?, 1).into_bytes(),
        before.as_ref().unwrap().1,
    ));
    let (merged, i) = rebase(path, &before, &now, &edited)?;
    let target = latest.lines().nth(i).context(STALE)?;
    let combined = text(&merged).context(STALE)?;
    let replacement = combined.lines().nth(i).context(STALE)?;
    ensure!(
        !target.is_empty()
            && latest.matches(target).count() == 1
            && latest.replacen(target, replacement, 1) == combined,
        STALE
    );
    call.expected = trees::seal(node, &a.id, &merged)?;
    Ok(json!({"oldString":target,"newString":replacement}))
}
fn begin(node: &Node, a: &mut Author, data: &Value) -> Result<Value> {
    let request = digest(data);
    if let Some(call) = &a.call {
        ensure!(
            call.request == request && call.outputs.is_none(),
            "Tool already running"
        );
        return Ok(json!({"replacement":call.replacement}));
    }
    let tool = field(data, "tool")?;
    ensure!(
        matches!(tool, "read" | "write" | "edit" | "glob" | "grep" | "shell"),
        "Unmanaged tool"
    );
    if matches!(tool, "edit" | "write" | "shell") {
        ensure!(
            !a.blocked,
            "This revision is held for review. Stop writing for this turn."
        );
        ensure!(
            review::reads(a)?.is_subset(&a.observed),
            "Read the approved joint files before continuing"
        );
    }
    let args = &data["input"];
    let work = a.work(node)?;
    for key in ["path", "filePath", "cwd", "workdir"] {
        if !args[key].is_null() {
            relative(&work, field(args, key)?)?;
        }
    }
    let path = relative(
        &work,
        args["filePath"]
            .as_str()
            .or_else(|| args["path"].as_str())
            .unwrap_or_default(),
    )?;
    if matches!(tool, "edit" | "write") {
        trees::check(&path)?;
    }
    if tool == "glob" {
        trees::check(field(args, "pattern")?)?;
    }
    let mut call = Call {
        request,
        id: field(data, "call")?.to_owned(),
        tool: tool.into(),
        path,
        base: a.head.clone(),
        started: chrono::Utc::now().timestamp_millis(),
        ..Default::default()
    };
    ensure!(
        !call.id.is_empty() && call.id.len() <= 512,
        "Invalid call ID"
    );
    if tool == "shell" {
        ensure!(
            args["background"] != true && args["shellID"].as_str().is_none_or(str::is_empty),
            "Only foreground commands are supported"
        );
        call.command = Some(digest(field(args, "command")?));
        call.cwd = relative(
            &work,
            args["workdir"]
                .as_str()
                .or_else(|| args["cwd"].as_str())
                .unwrap_or_default(),
        )?;
    }
    let plan = a.plan(node)?;
    let old = a.view.clone();
    let base = sessions::anchor(node, a)?;
    pin(node, a, &plan, &base)?;
    call.advanced = old != a.view;
    call.vector = plan.key;
    let replacement = if matches!(tool, "edit" | "write") {
        retarget(node, a, &base, &mut call, args)?
    } else {
        Value::Null
    };
    call.replacement = replacement.clone();
    a.call = Some(call);
    a.save(node)?;
    Ok(json!({"replacement":replacement}))
}
fn exec(node: &Node, a: &mut Author, data: &Value) -> Result<Value> {
    let mut call = a.call.clone().context("Missing active call")?;
    let cmd = field(data, "cmd")?;
    ensure!(
        call.tool == "shell"
            && call.command.as_ref() == Some(&digest(cmd))
            && call.outputs.is_none(),
        "Command does not match the active tool"
    );
    call.outputs = Some(Set::new());
    // Building the sandbox Git index touches only the immutable anchor. Do
    // not make editors wait for pack-objects or pin a script against a view
    // that can expire while the inspection repository is being prepared.
    call.started = 0;
    a.call = Some(call.clone());
    a.save(node)?;
    let base = sessions::anchor(node, a)?;
    let inspection = inspection::prepare(node, a, &base)?;
    call.started = chrono::Utc::now().timestamp_millis();
    a.call = Some(call.clone());
    a.save(node)?;
    let plan = a.plan(node)?;
    let inventory = pin(node, a, &plan, &base)?;
    if call.vector != plan.key {
        call.vector = plan.key;
        call.advanced = true;
    }
    let output = crate::sandbox::run(node, &a.work(node)?, cmd, &call.cwd, inspection)?;
    call.exit = Some(output["exit"].as_i64().context("Missing shell exit")?);
    let after = trees::scan(node, a, Some(&inventory))?;
    let allowed: Set<String> = serde_json::from_value(output["paths"].clone())?;
    let changes = trees::diff(&inventory, &after);
    ensure!(
        changes.keys().all(|k| allowed.contains(k)),
        "Concurrent edit outside sandbox"
    );
    call.output_hash = Some(digest(&changes));
    call.outputs = Some(changes.into_keys().collect());
    a.call = Some(call);
    a.save(node)?;
    Ok(output)
}
fn symbols(k: &str, v: &Body) -> Result<syntax::Facts> {
    if v.is_none() {
        return Ok(Default::default());
    }
    syntax::facts(k, text(v).context("Source size or encoding")?, None)
}
fn dependencies(
    node: &Node,
    a: &Author,
    base: &Inventory,
    layers: &Layers,
    edits: &Map<String, Body>,
) -> Result<()> {
    let mut peer_names = Set::new();
    let mut public = Set::new();
    let mut private = Map::new();
    let mut copies = Set::new();
    for (name, layer) in layers {
        if !layer.shared(&a.id) {
            continue;
        }
        let local = trees::read(node, &a.id, trees::entry(base, &a.delta, name))?;
        if layer.value != local {
            if let Some((bytes, _)) = &layer.value {
                if !bytes.is_empty() {
                    copies.insert(sha(bytes));
                }
            }
        }
        if !syntax::supports(name) {
            continue;
        }
        let current = symbols(name, &layer.value)?;
        let before = symbols(name, &local)?;
        let added = &current.writes - &before.writes;
        if let Some(exports) = current.exports {
            public.extend(&exports - &before.exports.unwrap_or_default());
            private.insert(name, added);
        } else {
            peer_names.extend(added);
        }
    }
    for (k, value) in edits {
        if let Some((bytes, _)) = value {
            ensure!(
                !copies.contains(&sha(bytes)),
                "Copied joint content is not an independent change"
            );
        }
        if !syntax::supports(k) {
            continue;
        }
        let own = trees::read(node, &a.id, trees::entry(base, &a.delta, k))?;
        let next = symbols(k, value)?;
        let reads = &next.reads - &symbols(k, &own)?.reads;
        let external = &reads - &next.writes;
        ensure!(
            reads.is_disjoint(&public)
                && external.is_disjoint(&peer_names)
                && private.get(k).is_none_or(|v| external.is_disjoint(v)),
            "New reference depends on a peer definition"
        );
    }
    Ok(())
}
fn candidate(
    node: &Node,
    a: &Author,
    base: &Inventory,
    changes: &Delta,
    plan: &Plan,
) -> Result<Author> {
    let call = a.call.as_ref().unwrap();
    ensure!(call.tool != "shell" || call.vector == plan.key, STALE);
    let mut next = a.clone();
    let mut layers = compose::layers(node, &plan.members, a, base, false)?;
    let mut expected = Map::new();
    let mut edits = Map::new();
    for (key, entry) in changes {
        let layer = if let Some(layer) = layers.get(key) {
            layer
        } else {
            layers.insert(
                key.clone(),
                compose::Layer::new(key, trees::read(node, &a.id, base.get(key))?)?,
            );
            &layers[key]
        };
        ensure!(call.expected.is_none() || call.expected == *entry, STALE);
        let prior = if call.expected.is_none() && call.previous.is_some() {
            call.previous.as_ref()
        } else {
            trees::entry(base, &a.view, key)
        };
        let original = trees::read(node, &a.id, prior)?;
        let mut output = trees::read(node, &a.id, entry.as_ref())?;
        if layer.value != original {
            ensure!(call.tool == "edit", STALE);
            output = rebase(key, &original, &layer.value, &output)?.0;
        }
        let own = trees::read(node, &a.id, trees::entry(base, &a.delta, key))?;
        let projection = layer.extract(&mut next, &own, &output)?;
        expected.insert(key, projection.expected);
        next.positions.remove(key);
        if let Some(pos) = projection
            .positions
            .filter(|_| projection.body != layer.base)
        {
            next.positions.insert(key.clone(), pos);
        }
        trees::apply(
            &mut next.delta,
            base,
            key,
            trees::seal(node, &a.id, &projection.body)?,
        );
        edits.insert(key.clone(), projection.body);
    }
    dependencies(node, a, base, &layers, &edits)?;
    review::validate(node, &next, base)?;
    let mut members = plan.members.clone();
    members[0] = next.clone();
    let result = compose::layers(node, &members, &next, base, true)?;
    review::check_view(&next, &result)?;
    for (k, v) in expected {
        let actual = if let Some(layer) = result.get(k) {
            &layer.value
        } else {
            &layers[k].base
        };
        ensure!(*actual == v, "Projection cannot reproduce the joint edit");
        trees::apply(&mut next.view, base, k, trees::seal(node, &a.id, actual)?);
        next.failed.remove(k);
    }
    next.clashes
        .retain(|_, v| v["key"].as_str().is_none_or(|s| !changes.contains_key(s)));
    next.call = None;
    next.advance(node, &call.id)?;
    if matches!(call.tool.as_str(), "edit" | "write") {
        next.seen.insert(
            call.path.clone(),
            Seen {
                entry: trees::entry(base, &next.view, &call.path).cloned(),
                independent: None,
            },
        );
    }
    Ok(next)
}

fn receipt(
    node: &Node,
    a: &mut Author,
    base: &Inventory,
    call: &Call,
    paths: &Set<String>,
    proposed: bool,
) -> Result<String> {
    if proposed {
        return Ok("正文改写已单独保留，等待专家确认。联合稿暂时保留原文，请勿重复改写。可继续完成你自己的其他章节。".into());
    }
    let mut result = vec![];
    let path = if paths.len() == 1 {
        paths.first().unwrap()
    } else {
        &call.path
    };
    if call.tool == "read" {
        let prior: Vec<_> = a
            .proposals
            .values()
            .filter(|p| p["key"] == *path)
            .filter_map(|v| v["proposal"].as_str())
            .map(|s| s.chars().take(300).collect::<String>())
            .collect();
        if !prior.is_empty() {
            result.push(format!(
                "以下改写已单独保留，等待专家确认。无需重复写入。{}",
                prior.join(" / ")
            ));
        }
        if review::reads(a)?.contains(path) {
            let before = trees::read(node, &a.id, base.get(path))?;
            let own = trees::read(node, &a.id, trees::entry(base, &a.delta, path))?;
            let delta = similar::TextDiff::from_lines(
                text(&before).unwrap_or_default(),
                text(&own).unwrap_or_default(),
            )
            .unified_diff()
            .context_radius(2)
            .to_string();
            let excerpt = if delta.is_empty() {
                "(empty)".to_owned()
            } else {
                delta.chars().take(5000).collect()
            };
            result.push(format!("Expert continuation. Your own changes (other tasks excluded). Follow the approved scope only. Keep your independent work.\n{excerpt}"));
        }
    }
    if syntax::supports(path) && (!paths.is_empty() || call.tool == "read") {
        let own = trees::read(node, &a.id, trees::entry(base, &a.delta, path))?;
        let shared = trees::read(node, &a.id, trees::entry(base, &a.view, path))?;
        if let (Some(l), Some(r)) = (text(&own), text(&shared)) {
            if let Ok((single, joint)) = syntax::pair(path, l, r) {
                if single.len().max(joint.len()) <= 350 {
                    if let Some(s) = a.seen.get_mut(path) {
                        s.independent = Some(digest(&(&a.head, single)));
                    }
                    result.push(format!("Parallel workspace. Read/Edit/Shell use combined code. Peer changes excluded from delivery.\nCombined: {joint}\nThis task alone: {single}"));
                }
            }
        }
    }
    if result.is_empty() && (call.advanced || call.expected.is_some()) {
        result.push(if a.document.is_some(){"共写文档有更新。其他任务的章节不会进入你的独立稿，改写他人正文将作为待确认方案保存。"}else{"Shared development snapshot updated by parallel tasks before this tool."}.into());
    }
    Ok(result.join("\n"))
}
fn complete(
    node: &Node,
    a: &mut Author,
    base: &Inventory,
    call: &Call,
    inspected: &mut Option<Delta>,
    data: &Value,
) -> Result<Value> {
    let before = trees::inventory(base, &a.view);
    let after = trees::scan(node, a, Some(&before))?;
    let changes = inspected.insert(trees::diff(&before, &after));
    let paths: Set<_> = changes.keys().cloned().collect();
    if let Some(hash) = &call.output_hash {
        ensure!(
            hash == &digest(changes),
            "Script output changed before publication"
        );
    }
    let allowed = match call.tool.as_str() {
        "edit" | "write" => Set::from([call.path.clone()]),
        "shell" => {
            ensure!(
                call.outputs.is_some(),
                "Shell did not enter the controlled runner"
            );
            ensure!(
                call.exit.is_some(),
                "Sandbox execution or output verification failed; no changes accepted"
            );
            call.outputs.clone().context("Missing command outputs")?
        }
        _ => Set::new(),
    };
    ensure!(paths.is_subset(&allowed), "Tool write set mismatch");
    if call.tool == "read" && before.contains_key(&call.path) {
        a.seen.insert(
            call.path.clone(),
            Seen {
                entry: before.get(&call.path).cloned(),
                independent: None,
            },
        );
        if a.observed.len() < 64 || review::reads(a)?.contains(&call.path) {
            a.observed.insert(call.path.clone());
        }
    }
    if paths.is_empty() {
        ensure!(call.expected.is_none(), "Expected Edit was not applied");
        let feedback = receipt(node, a, base, call, &paths, false)?;
        a.call = None;
        return sessions::finish(node, a, "end", data, Ok(json!({"feedback":feedback})));
    }
    review::check_writes(a, &paths)?;
    for k in &paths {
        ensure!(!a.links.contains(k), "Tracked links are read-only");
        ensure!(
            a.path_for(a, k).is_some(),
            "File outside bound repositories"
        );
    }
    // Persist rejected drafts as immutable evidence without exposing them in a
    // task, another reader's view, or a delivery.
    let raw = json!({"parent":a.head,"view":a.view,"call":call.id,"changes":changes});
    let draft = digest(&raw);
    node.put(&format!("joint.revision.{}", a.id), &draft, &raw)?;
    ensure!(
        call.exit.is_none_or(|x| x == 0),
        "Script failed; its write set was isolated"
    );
    if matches!(call.tool.as_str(), "edit" | "write") {
        sessions::wait_script(node, a)?;
    }
    let lock = node.lock(&format!("joint.work.{}", a.workspace));
    for _ in 0..3 {
        let plan = a.plan(node)?;
        let outcome = candidate(node, a, base, changes, &plan);
        let _gate = lock.lock();
        if !plan.fresh(node)? {
            continue;
        }
        let mut next = match outcome {
            Ok(n) => n,
            Err(err) => {
                if err.to_string() != STALE {
                    review::record(node, a, base, changes, &draft)?;
                }
                return Err(err);
            }
        };
        let proposed = a.proposals != next.proposals;
        let target = trees::inventory(base, &next.view);
        if after != target {
            trees::update(node, &next, &after, &target)?;
        }
        let feedback = receipt(node, &mut next, base, call, &paths, proposed)?;
        return sessions::finish(node, &next, "end", data, Ok(json!({"feedback":feedback})));
    }
    bail!(STALE)
}
fn end(node: &Node, a: &mut Author, data: &Value, abort: bool) -> Result<Value> {
    let call = a.call.clone().context("Stale tool completion")?;
    ensure!(
        data["call"] == call.id && call.base == a.head,
        "Stale tool completion"
    );
    let base = sessions::anchor(node, a)?;
    let mut inspected = None;
    let err = if abort {
        None
    } else {
        match complete(node, a, &base, &call, &mut inspected, data) {
            Ok(result) => return Ok(result),
            Err(error) => Some(error),
        }
    };
    // Keep ownership of a failed call until restoration is durable. Retrying
    // an interrupted abort cannot publish the unconfirmed tool output.
    trees::restore(node, a, &base)?;
    if let Some(error) = &err {
        let clean_shell = call.tool == "shell"
            && inspected.as_ref().is_some_and(Delta::is_empty)
            && call.outputs.as_ref().is_none_or(Set::is_empty)
            && call
                .output_hash
                .as_ref()
                .is_none_or(|h| h == &digest(&Delta::new()));
        let changes = inspected.unwrap_or_default();
        if !clean_shell {
            a.seen.clear();
            a.failed.extend(changes.keys().cloned());
            if changes.is_empty() {
                if matches!(call.tool.as_str(), "write" | "edit") {
                    a.failed.insert(call.path.clone());
                } else {
                    a.failed.insert("unsealed".into());
                }
            }
        }
        if !changes.is_empty() && error.to_string() != STALE {
            let stamp = digest(&(&a.view, changes.keys().collect::<Vec<_>>()));
            let count = a.conflicts.entry(stamp).or_insert(0);
            *count += 1;
            a.blocked |= *count >= 2;
        }
    }
    a.call = None;
    let outcome = if a.blocked {
        Err(anyhow::anyhow!(
            "Overlapping change isolated. Stop writing for this turn; independent review required."
        ))
    } else {
        err.map_or_else(|| Ok(json!({})), Err)
    };
    sessions::finish(node, a, if abort { "abort" } else { "end" }, data, outcome)
}
pub(super) fn invoke(node: &Node, action: &str, data: &Value) -> Result<Value> {
    let sid = id(field(data, "sid")?)?;
    let binding = node.get(SESSION, sid)?.context("Unbound session")?;
    let task = id(field(&binding, "task")?)?;
    let lock = node.lock(&format!("joint.author.{task}"));
    let _guard = lock.lock();
    #[cfg(target_os = "linux")]
    if binding["pending"] == true {
        return preview::settle(node, task, &binding, action, data);
    }
    ensure!(binding["pending"] != true, "Session not approved");
    let mut a = Author::checked(node, task, &binding)?;
    ensure!(
        a.open && a.session.as_deref() == Some(sid),
        "Session revoked"
    );
    if matches!(action, "begin" | "end" | "abort") {
        if let Some(result) = sessions::previous(node, &a, action, data)? {
            return Ok(result);
        }
    }
    match action {
        // A timed-out begin can still be queued. Fence it if abort wins.
        "abort" if a.call.is_none() => sessions::finish(node, &a, "abort", data, Ok(json!({}))),
        "begin" => begin(node, &mut a, data),
        "exec" => exec(node, &mut a, data),
        "end" | "abort" => end(node, &mut a, data, action == "abort"),
        _ => bail!("Unknown tool operation"),
    }
}
