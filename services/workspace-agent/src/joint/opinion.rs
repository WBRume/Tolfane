//! Read-only document review. Only quotations verified against the sealed
//! passages can become choices. Neither file paths nor authors come from AI.
use super::editorial::Part;
use super::*;
// Semantic document review deliberately has no model or provider client here.
// The platform can validate quotations and deterministic structural facts, but
// it must not call OpenCode, install a plugin, or impose an Agent network
// policy. A caller that needs business-level judgement receives an explicit
// unknown result and the normal expert review gate remains closed.
fn unavailable_review<T>() -> Result<T> {
    bail!("SEMANTIC_REVIEW_REQUIRES_EXPERT")
}

#[allow(dead_code)]
fn index(v: &Value, max: usize) -> Result<usize> {
    v.as_u64()
        .and_then(|i| usize::try_from(i).ok())
        .filter(|i| *i < max)
        .context("Invalid passage index")
}
#[allow(dead_code)]
pub(super) fn verify(parts: &[Part], answer: &Value) -> Result<Vec<Value>> {
    if *answer == json!({"status":"clear","issues":[]}) {
        return Ok(vec![]);
    }
    let items = answer["issues"].as_array().context("Invalid issues")?;
    ensure!(
        answer["status"] == "conflict" && (1..=24).contains(&items.len()),
        "Inconclusive document review"
    );
    let mut result = vec![];
    for item in items {
        let i = index(&item["left"], parts.len())?;
        let j = index(&item["right"], parts.len())?;
        ensure!(i != j, "Duplicate passage");
        let mut pair = vec![];
        for (idx, name) in [(i, "a"), (j, "b")] {
            let part = &parts[idx];
            let quote = field(item, name)?.trim();
            ensure!(
                (2..=240).contains(&quote.chars().count()) && part.body.contains(quote),
                "Unsubstantiated quotation"
            );
            pair.push(json!({"index":idx,"quote":quote,"line":part.line,"title":part.title}));
        }
        let reason = field(item, "reason")?.trim();
        ensure!(
            (1..=500).contains(&reason.chars().count()),
            "Missing explanation"
        );
        result.push(json!({"passages":pair,"reason":reason}));
    }
    Ok(result)
}
pub(super) fn evaluate(_node: &Node, _a: &Author, _parts: &[Part]) -> Result<Vec<Value>> {
    unavailable_review()
}
#[allow(dead_code)]
pub(super) fn proof(parts: &[Part], answer: &Value, required: &Set<String>) -> Result<Vec<Value>> {
    ensure!(
        answer["pass"] == true && !required.is_empty(),
        "Expert conclusion not supported"
    );
    let mut witnessed = Set::new();
    let mut result = vec![];
    for p in answer["proof"]
        .as_array()
        .context("No supporting quotations")?
    {
        let item = &parts[index(&p["index"], parts.len())?];
        let quote = field(p, "quote")?.trim();
        ensure!(
            (2..=600).contains(&quote.chars().count()) && item.body.contains(quote),
            "Missing acceptance evidence"
        );
        witnessed.insert(item.key.clone());
        result.push(json!({"path":item.key,"quote":quote}));
    }
    ensure!(
        required.is_subset(&witnessed),
        "Incomplete acceptance evidence"
    );
    Ok(result)
}
pub(super) fn approve(
    _node: &Node,
    members: &[Author],
    parts: &[Part],
    rules: &Map<String, Value>,
) -> Result<Vec<Value>> {
    let _ = (members, parts, rules);
    unavailable_review()
}
