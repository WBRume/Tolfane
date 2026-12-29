//! Bind document review to the same immutable task vector as code review.
use super::*;
use compose::Layers;
pub(super) const POLICY: &str = "joint-content-5";
#[derive(Default, Clone)]
pub(super) struct Part {
    pub key: String,
    pub authors: Set<String>,
    pub code: bool,
    pub title: String,
    pub line: usize,
    pub body: String,
}
pub(super) fn sections(base: &Part, text: &str) -> Result<Vec<Part>> {
    let outline = document::headings(text, 6)?;
    let mut result = vec![];
    if outline.is_empty() || outline.len() > 96 {
        return Ok(result);
    }
    let intro = text[..outline[0].0].trim();
    if !intro.is_empty() {
        result.push(Part {
            title: "前言".into(),
            line: 1,
            body: intro.to_string(),
            ..base.clone()
        });
    }
    let mut parents = Map::new();
    for (i, &(start, level, title)) in outline.iter().enumerate() {
        parents.retain(|k, _| *k < level);
        parents.insert(level, title);
        let end = outline.get(i + 1).map_or(text.len(), |v| v.0);
        let body = text[start..end].split_once('\n').map_or("", |v| v.1.trim());
        if body.is_empty() {
            continue;
        }
        let titles: Vec<_> = parents.range(2..).map(|v| *v.1).collect();
        result.push(Part {
            title: if titles.is_empty() {
                title.to_string()
            } else {
                titles.join(" / ")
            },
            line: text[..start].matches('\n').count() + 1,
            body: body.into(),
            ..base.clone()
        });
    }
    Ok(result)
}
pub(super) fn parts(members: &[Author], layers: &Layers) -> Result<Vec<Part>> {
    let mut result = vec![];
    let owner = &members[0];
    for (key, layer) in layers {
        let code = !document::supported(key);
        if layer.value.is_none() || compose::is_test(key) || code && !syntax::supports(key) {
            continue;
        }
        if members.iter().any(|m| owner.path_for(m, key).is_none()) {
            continue;
        }
        let text = compose::text(&layer.value).context("Unreviewable text")?;
        ensure!(text.len() <= 4 * 48000, "Review range too large");
        if text.trim().is_empty() {
            continue;
        }
        let base = Part {
            key: key.clone(),
            authors: layer.owners.clone(),
            code,
            ..Default::default()
        };
        if let Some(c) = layer.chapters.as_ref().filter(|v| !v.parts.is_empty()) {
            let mut blocks: Vec<_> = c.parts.iter().collect();
            blocks.sort_by_key(|v| v.1 .0);
            let mut offset = c.title.as_ref().unwrap().len();
            for (title, (_, author, block)) in blocks {
                let start = offset + block.len() - block.trim_start().len();
                result.push(Part {
                    title: title.clone(),
                    line: text[..start].matches('\n').count() + 1,
                    authors: Set::from([author.clone()]),
                    body: block.trim().into(),
                    ..base.clone()
                });
                offset += block.len();
            }
        } else {
            let items = if code { vec![] } else { sections(&base, text)? };
            if items.is_empty() {
                result.push(Part {
                    title: key.rsplit('/').next().unwrap().into(),
                    line: 1,
                    body: text.to_string(),
                    ..base
                });
            } else {
                result.extend(items);
            }
        }
    }
    ensure!(
        !result.is_empty()
            && result.len() <= 96
            && result.iter().map(|v| v.body.chars().count()).sum::<usize>() <= 48000,
        "Review limit"
    );
    Ok(result)
}
pub(super) fn issue(
    members: &[Author],
    parts: &[Part],
    passages: &[Value],
    reason: &str,
    kind: &str,
    alternatives: &Map<String, String>,
) -> Result<Value> {
    let owner = &members[0];
    let touched: Vec<_> = passages
        .iter()
        .map(|p| &parts[p["index"].as_u64().unwrap() as usize])
        .collect();
    let mut leaders: Set<_> = touched
        .iter()
        .filter(|p| p.code)
        .flat_map(|p| p.authors.iter().cloned())
        .collect();
    if leaders.is_empty() {
        leaders = touched[0].authors.clone();
    }
    let mut reads = Map::new();
    let mut writes = Map::new();
    let mut choices = Map::new();
    for member in members {
        let task = &member.id;
        if owner.document.is_none()
            && !alternatives.contains_key(task)
            && !touched.iter().any(|p| p.authors.contains(task))
        {
            continue;
        }
        let path = |key: &str| {
            owner
                .path_for(member, key)
                .context("Document baseline changed")
        };
        reads.insert(
            task,
            touched
                .iter()
                .map(|p| path(&p.key))
                .collect::<Result<Set<_>>>()?,
        );
        writes.insert(
            task,
            parts
                .iter()
                .filter(|p| {
                    p.authors.contains(task)
                        && (owner.document.is_some() || touched.iter().any(|t| t.key == p.key))
                })
                .map(|p| path(&p.key))
                .collect::<Result<Set<_>>>()?,
        );
        let source = if alternatives.is_empty() {
            touched
                .iter()
                .zip(passages)
                .filter(|(p, _)| p.authors.contains(task))
                .map(|(_, v)| field(v, "quote"))
                .collect::<Result<Vec<_>>>()?
                .join("\n")
        } else if let Some(s) = alternatives.get(task) {
            s.clone()
        } else if touched[0].authors.contains(task) {
            field(&passages[0], "quote")?.into()
        } else {
            String::new()
        };
        choices.insert(task,json!({"head":member.head,"job":member.job,"open":member.open,"stale":false,"source":source.chars().take(6000).collect::<String>(),"isolated":alternatives.contains_key(task)}));
    }
    let key = &touched[0].key;
    let info = json!({"kind":kind,"question":reason,"passages":passages,"leaders":leaders,"reads":reads,"writes":writes});
    Ok(
        json!({"slot":digest(&(&owner.workspace,key,&info)),"path":key,"line":touched[0].line,"choices":choices,"editorial":info}),
    )
}
pub(super) fn proposals(members: &[Author], parts: &[Part]) -> Result<Vec<Value>> {
    let mut grouped = Map::new();
    for member in members {
        for draft in member.proposals.values() {
            let key = member
                .path_for(&members[0], field(draft, "key")?)
                .context("Document mapping changed")?;
            let index = (key, field(draft, "section")?, field(draft, "owner")?);
            grouped
                .entry(index)
                .or_insert_with(Map::new)
                .insert(member.id.clone(), field(draft, "proposal")?.to_owned());
        }
    }
    let mut result = vec![];
    for ((key, title, owner), mut drafts) in grouped {
        let (i, part) = parts
            .iter()
            .enumerate()
            .find(|(_, p)| p.key == key && p.title == title && p.authors.contains(owner))
            .context("Proposed section moved")?;
        let original = part
            .body
            .split_once('\n')
            .context("Missing section")?
            .1
            .trim();
        drafts.retain(|_, v| v != original);
        if drafts.is_empty() {
            continue;
        }
        let mut seen = Set::new();
        let passages: Vec<_> = std::iter::once(original)
            .chain(drafts.values().map(String::as_str))
            .filter(|q| seen.insert(*q))
            .map(|q| json!({"index":i,"title":title,"line":part.line,"quote":q}))
            .collect();
        result.push(issue(
            members,
            parts,
            &passages,
            &format!("「{title}」有多种写法，最终应如何表述？"),
            "sentence",
            &drafts,
        )?);
    }
    Ok(result)
}
fn evaluate(node: &Node, members: &[Author], layers: &Layers) -> Result<Value> {
    let mut rules = Map::new();
    for r in members
        .iter()
        .flat_map(|m| &m.rules)
        .filter(|r| !r["editorial"].is_null())
    {
        let required: Set<_> = r["heads"]
            .as_object()
            .context("Missing heads")?
            .keys()
            .collect();
        let present: Set<_> = members
            .iter()
            .filter(|m| m.rules.contains(r))
            .map(|m| &m.id)
            .collect();
        if present == required {
            rules.insert(field(r, "version")?.to_owned(), r.clone());
        } else if members.iter().any(|m| r["jobs"][&m.id] == m.job) {
            return Ok(json!({"status":"writing","issues":[],"evidence":[]}));
        }
    }
    let items = parts(members, layers)?;
    let mut issues = proposals(members, &items)?;
    let mut evidence: Vec<_> = issues
        .iter()
        .map(|v| json!({"passages":v["editorial"]["passages"],"reason":v["editorial"]["question"]}))
        .collect();
    // Separate release notes for independent code edits carry no
    // cross-author contract unless the text actually refers to another path.
    let related = items.iter().filter(|p| !p.code).any(|doc| {
        doc.authors.len() > 1
            || items.iter().any(|other| {
                !other.authors.is_subset(&doc.authors)
                    && (other.key == doc.key
                        || doc.body.contains(&other.key)
                        || doc
                            .body
                            .contains(other.key.rsplit('/').next().unwrap_or(&other.key)))
            })
    });
    if items.len() > 1 && (related || !rules.is_empty()) {
        let answer = match opinion::evaluate(node, &members[0], &items) {
            Ok(result) => result,
            Err(e) if issues.is_empty() => return Err(e),
            Err(_) => vec![],
        };
        for item in answer {
            let pair = item["passages"].as_array().context("Missing passage")?;
            let codes = pair
                .iter()
                .filter(|p| items[p["index"].as_u64().unwrap() as usize].code)
                .count();
            if codes == pair.len() {
                continue;
            }
            let kind = if codes > 0 { "mixed" } else { "chapters" };
            issues.push(issue(
                members,
                &items,
                pair,
                field(&item, "reason")?,
                kind,
                &Map::new(),
            )?);
            evidence.push(item);
        }
    }
    let status = if issues.is_empty() {
        "clear"
    } else {
        "conflict"
    };
    let mut result =
        json!({"status":status,"issues":issues,"evidence":evidence,"proof":[],"approved":[]});
    if issues.is_empty() && !rules.is_empty() {
        result["proof"] = json!(opinion::approve(node, members, &items, &rules)?);
        result["approved"] = json!(rules.keys().collect::<Vec<_>>());
    }
    Ok(result)
}
pub(super) fn inspect(node: &Node, plan: &Plan) -> Result<Option<Value>> {
    if plan.members.len() < 2
        || !plan.owner().participating
        || plan.members.iter().any(|m| m.open || m.head != m.installed)
        || !plan
            .members
            .iter()
            .any(|m| m.document.is_some() || m.delta.keys().any(|k| document::supported(k)))
    {
        return Ok(None);
    }
    let mut members = plan.members.clone();
    members.sort_by(|l, r| l.id.cmp(&r.id));
    let stamp: Vec<_> = members
        .iter()
        .map(|m| {
            json!([
                m.id,
                m.head,
                m.job,
                m.generation,
                m.positions,
                m.proposals,
                m.rules
            ])
        })
        .collect();
    let version = digest(&(POLICY, &members[0].workspace, stamp));
    let gate = node.lock(&format!("joint.review.{version}"));
    let _guard = gate.lock();
    let cache = format!("joint.review.{}", members[0].id);
    if let Some(v) = node.get(&cache, &version)? {
        return Ok(Some(v));
    }
    document::drafts(node, &mut members)?;
    let owner = &members[0];
    // Release notes attached to separate SDK changes need no speculative
    // source merge. Keep shared texts, explicit references and pinned reviews.
    if !members.iter().any(|m| {
        m.document.is_some()
            || !m.proposals.is_empty()
            || m.rules.iter().any(|r| !r["editorial"].is_null())
    }) {
        let mut linked = false;
        for m in &members {
            for (path, blob) in m.delta.iter().filter(|(k, _)| document::supported(k)) {
                let body = trees::read(node, &m.id, blob.as_ref())?;
                let text = compose::text(&body).unwrap_or_default();
                linked |= members.iter().filter(|peer| peer.id != m.id).any(|peer| {
                    peer.delta.keys().any(|key| {
                        peer.path_for(m, key).is_some_and(|mapped| {
                            &mapped == path
                                || text.contains(mapped.rsplit('/').next().unwrap_or(&mapped))
                        })
                    })
                });
            }
        }
        if !linked {
            return Ok(None);
        }
    }
    let layers = compose::layers(node, &members, owner, &owner.baseline(node)?, false)?;
    if !layers
        .iter()
        .any(|(k, l)| document::supported(k) && l.value.is_some())
    {
        return Ok(None);
    }
    let result = evaluate(node, &members, &layers).unwrap_or_else(
        |_| json!({"status":"unknown","issues":[],"evidence":[],"proof":[],"approved":[]}),
    );
    if matches!(result["status"].as_str(), Some("clear" | "conflict")) && plan.fresh(node)? {
        node.put(&cache, &version, &result)?;
    }
    Ok(Some(result))
}
pub(super) fn preview(node: &Node, plan: &Plan, data: &Value) -> Result<Value> {
    let owner = plan.owner();
    let key = field(data, "key")?;
    trees::check(key)?;
    let expected = data["expected"].as_str().filter(|s| !s.is_empty());
    ensure!(
        (data["workspace"].is_null() || data["workspace"] == owner.workspace)
            && (data["job"].is_null() || data["job"] == owner.job),
        "文档所属任务已经变化"
    );
    let mut drafts = plan.members.clone();
    drafts.sort_by(|l, r| l.id.cmp(&r.id));
    document::drafts(node, &mut drafts)?;
    let layers = compose::layers(node, &drafts, owner, &owner.baseline(node)?, false)?;
    let Some(layer) = layers.get(key).filter(|l| {
        owner.participating
            && document::supported(key)
            && (l.owners.contains(&owner.id)
                || drafts
                    .iter()
                    .any(|m| m.id == owner.id && !m.proposals.is_empty()))
            && l.value.is_some()
    }) else {
        ensure!(expected.is_none(), "此文件未参与共写");
        return Ok(Value::Null);
    };
    let text = compose::text(&layer.value).context("文档格式无效")?;
    let mut stamp: Vec<_> = plan
        .members
        .iter()
        .map(|m| (&m.id, m.generation, &m.job, &m.head))
        .collect();
    stamp.sort();
    let location = owner
        .repositories
        .iter()
        .find_map(|r| r.relative(key).map(|name| json!([r.identity(), name])))
        .unwrap_or_else(|| json!(key));
    let version = digest(&(POLICY, &owner.workspace, location, stamp, text));
    ensure!(
        expected.is_none_or(|v| v == version),
        "合稿已更新，请重新预览"
    );
    let mut result = json!({"version":version,"authors":layer.owners,"issues":[],"text":text});
    let status = if plan.members.iter().any(|m| m.open || m.head != m.installed) {
        "writing"
    } else if drafts.iter().any(|m| {
        !m.failed.is_empty()
            || owner.document.is_some()
                && !layer.owners.contains(&m.id)
                && m.proposals.is_empty()
                && m.rules.is_empty()
    }) {
        "unfinished"
    } else if plan.members.len() < 2 {
        "solo"
    } else {
        let check = inspect(node, plan)?.context("没有可验证的联合稿")?;
        result["issues"] = check["evidence"].clone();
        result["status"] = check["status"].clone();
        if check["status"] == "clear"
            && layer.owners.len() < 2
            && check["approved"].as_array().is_none_or(Vec::is_empty)
        {
            "solo"
        } else {
            ""
        }
    };
    if !status.is_empty() {
        result["status"] = json!(status);
    }
    ensure!(plan.fresh(node)?, "合稿已更新，请重新预览");
    ensure!(
        expected.is_none() || result["status"] == "clear",
        "还有待核对的章节，暂不能联合导出"
    );
    Ok(result)
}
