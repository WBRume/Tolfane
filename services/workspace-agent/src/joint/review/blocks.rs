//! A multi-line dispute is a set of complete, overlapping edits against
//! the immutable base. A losing task drops only its own disputed hunks.
//! No other author's bytes are installed or subtracted from a shared tree.
use super::*;
use similar::{capture_diff_slices, Algorithm, DiffTag};

type Span = (usize, usize);

fn touches((start, end): Span, (low, high): Span) -> bool {
    if start == end {
        low < start && start < high
    } else {
        start < high && low < end
    }
}

fn changes<'a>(base: &'a str, own: &'a str) -> Result<Vec<(Span, String)>> {
    let old = base.split_inclusive('\n').collect::<Vec<_>>();
    let new = own.split_inclusive('\n').collect::<Vec<_>>();
    ensure!(old.len() + new.len() <= 30000, "File too large to review");
    Ok(capture_diff_slices(Algorithm::Patience, &old, &new)
        .into_iter()
        .filter(|op| op.tag() != DiffTag::Equal)
        .map(|op| {
            (
                (op.old_range().start, op.old_range().end),
                new[op.new_range()].concat(),
            )
        })
        .collect())
}

fn normalize(spans: &mut Vec<Span>) {
    spans.sort_unstable();
    let mut out: Vec<Span> = vec![];
    for (lo, hi) in spans.drain(..) {
        if let Some(last) = out.last_mut().filter(|v| v.1 > lo) {
            last.1 = last.1.max(hi);
        } else {
            out.push((lo, hi));
        }
    }
    *spans = out;
}

fn affected(diffs: &[(Span, String)], spans: &[Span]) -> Vec<(Span, String)> {
    diffs
        .iter()
        .filter(|(s, _)| spans.iter().any(|p| touches(*s, *p)))
        .cloned()
        .collect()
}

pub(super) fn group(
    node: &Node,
    plan: &Plan,
    key: &str,
    input: &trees::Body,
    rows: Vec<Value>,
) -> Result<Vec<Value>> {
    let mut groups = Map::<Vec<String>, Vec<Value>>::new();
    for item in rows {
        let ids = item["choices"]
            .as_object()
            .context("Invalid choices")?
            .keys()
            .cloned()
            .collect();
        groups.entry(ids).or_default().push(item);
    }
    let mut result = vec![];
    for (ids, mut items) in groups {
        if items.len() == 1 {
            result.append(&mut items);
            continue;
        }
        let base = compose::text(input).context("Missing base")?;
        let mut spans = items
            .iter()
            .map(|i| {
                let n = i["line"].as_u64().unwrap() as usize;
                (n - 1, n)
            })
            .collect::<Vec<_>>();
        let mut diffs = Map::new();
        for id in &ids {
            let m = plan
                .members
                .iter()
                .find(|m| &m.id == id)
                .context("Missing member")?;
            let path = plan.owner().path_for(m, key).context("Missing file")?;
            let body = trees::read(node, id, m.delta[&path].as_ref())?;
            diffs.insert(
                id,
                changes(base, compose::text(&body).context("Missing candidate")?)?,
            );
        }
        // Include complete replacement/deletion ranges even when one task
        // extracted a method and another changed its original body.
        normalize(&mut spans);
        for _ in 0..64 {
            let old = spans.clone();
            for edits in diffs.values() {
                spans.extend(
                    edits
                        .iter()
                        .map(|(s, _)| *s)
                        .filter(|s| s.0 < s.1 && old.iter().any(|p| touches(*s, *p))),
                );
            }
            normalize(&mut spans);
            if old == spans {
                break;
            }
        }
        let mut issue = items.remove(0);
        issue["ranges"] = json!(spans);
        for winner in &ids {
            let selected = affected(&diffs[winner], &spans);
            ensure!(!selected.is_empty(), "Empty review scope");
            let mut locks = Map::new();
            for id in &ids {
                let expected = if id == winner {
                    selected.clone()
                } else {
                    vec![]
                };
                locks.insert(id, digest(&expected));
            }
            let code = selected
                .iter()
                .map(|((start, end), body)| format!("L{}–{}\n{}", start + 1, end, body.trim_end()))
                .collect::<Vec<_>>()
                .join("\n");
            issue["choices"][winner]["source"] = json!(code.chars().take(3000).collect::<String>());
            issue["choices"][winner]["projections"] = json!(locks);
        }
        result.push(issue);
    }
    Ok(result)
}

fn restore(base: &str, own: &str, spans: &[Span]) -> Result<String> {
    let old = base.split_inclusive('\n').collect::<Vec<_>>();
    let new = own.split_inclusive('\n').collect::<Vec<_>>();
    let mut out = String::new();
    for op in capture_diff_slices(Algorithm::Patience, &old, &new) {
        let span = (op.old_range().start, op.old_range().end);
        if op.tag() != DiffTag::Equal && spans.iter().any(|p| touches(span, *p)) {
            ensure!(
                spans.iter().any(|(lo, hi)| *lo <= span.0 && *hi >= span.1),
                "Incomplete conflict scope"
            );
            out.extend(old[op.old_range()].iter().copied());
        } else {
            out.extend(new[op.new_range()].iter().copied());
        }
    }
    Ok(out)
}

pub(super) fn apply(
    node: &Node,
    a: &mut Author,
    rule: &Value,
    project: bool,
    base: &Inventory,
) -> Result<()> {
    let name = key(a, rule)?;
    let spans: Vec<Span> = serde_json::from_value(rule["ranges"].clone())?;
    ensure!(!spans.is_empty(), "Empty reviewed ranges");
    let input = trees::read(node, &a.id, base.get(&name))?;
    let original = compose::text(&input).context("Missing base")?;
    let own = trees::read(node, &a.id, trees::entry(base, &a.delta, &name))?;
    let text = compose::text(&own).context("Missing reviewed text")?;
    let result = if project && rule["winner"] != a.id {
        restore(original, text, &spans)?
    } else {
        text.to_string()
    };
    let edits = changes(original, &result)?;
    ensure!(
        rule["projections"][&a.id] == digest(&affected(&edits, &spans)),
        "Reviewed block changed"
    );
    if result != text {
        syntax::validate(&name, &result)?;
        let body = Some((result.into_bytes(), own.as_ref().unwrap().1));
        trees::apply(&mut a.delta, base, &name, trees::seal(node, &a.id, &body)?);
        a.positions.remove(&name);
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn remove_own_disputed_hunks_only() -> Result<()> {
    let base = "def foo():\n    a=1\n    b=2\n    return a+b\n\ndef bar():\n    pass\n";
    let own = "def foo():\n    return diagnose()\n\ndef bar():\n    return 7\n";
    let spans = [(1, 4)];
    let cut = restore(base, own, &spans)?;
    assert_eq!(cut, base.replace("pass", "return 7"));
    assert!(affected(&changes(base, &cut)?, &spans).is_empty());
    assert!(!affected(&changes(base, own)?, &spans).is_empty());
    assert!(restore(base, own, &[(1, 2)]).is_err());
    Ok(())
}
