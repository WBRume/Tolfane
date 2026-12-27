//! Each file is composed from independent, immutable editions. A tool publishes
//! only its own delta against the exact view it actually saw.
use super::*;
use rayon::prelude::*;
use similar::{capture_diff_slices, Algorithm};
use trees::Body;
pub(super) type Positions = Map<String, Vec<u64>>;
type Rows = Map<u64, String>;
type Sources = Map<String, (Body, Option<Vec<u64>>)>;
pub(super) type Layers = Map<String, Layer>;
pub(super) struct Projection {
    pub body: Body,
    pub expected: Body,
    pub positions: Option<Vec<u64>>,
}
impl Projection {
    pub fn opaque(body: &Body) -> Self {
        Self {
            body: body.clone(),
            expected: body.clone(),
            positions: None,
        }
    }
}
pub(super) fn text(value: &Body) -> Option<&str> {
    let bytes = &value.as_ref()?.0;
    if bytes.len() > MAX_TEXT || bytes.contains(&0) {
        return None;
    }
    std::str::from_utf8(bytes).ok()
}
pub(super) fn is_test(path: &str) -> bool {
    let name = Path::new(path)
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    name.starts_with("test_")
        || name.ends_with("test")
        || name.ends_with("tests")
        || name.ends_with(".spec")
        || path
            .split('/')
            .any(|s| matches!(s, "test" | "tests" | "__tests__" | "spec"))
}
pub(super) fn sequence(len: usize) -> Result<Vec<u64>> {
    ensure!(len <= (u64::MAX / STEP) as usize, "Too many lines");
    Ok((1..=len as u64).map(|i| i * STEP).collect())
}
pub(super) fn rows(body: &Body, positions: Option<&Vec<u64>>) -> Result<Rows> {
    let Some(t) = text(body) else {
        return Ok(Map::new());
    };
    let lines: Vec<_> = t.split_inclusive('\n').collect();
    let keys = if let Some(p) = positions {
        p.to_owned()
    } else {
        sequence(lines.len())?
    };
    ensure!(
        keys.len() == lines.len() && keys.windows(2).all(|v| v[0] < v[1]),
        "Ambiguous row positions"
    );
    Ok(keys
        .into_iter()
        .zip(lines.into_iter().map(str::to_string))
        .collect())
}
pub(super) fn rendered(r: &Rows, mode: bool) -> Body {
    Some((r.values().cloned().collect::<String>().into_bytes(), mode))
}
fn change(
    name: &str,
    base: Option<&String>,
    left: Option<&String>,
    right: Option<&String>,
    dest: &mut Rows,
    rank: u64,
) -> Result<()> {
    if right == base {
        return Ok(());
    }
    if left == base {
        match right {
            Some(s) => {
                dest.insert(rank, s.clone());
            }
            None => {
                dest.remove(&rank);
            }
        }
    } else if let (Some(b), Some(l), Some(r)) = (base, left, right) {
        dest.insert(rank, syntax::merge(name, b, l, r)?);
    } else {
        bail!("Overlapping line ownership")
    }
    Ok(())
}
// A replacement can insert declarations ABOVE a modified return. Positional
// zipping assigns the original statement to the declaration and makes the
// return look like someone else's insertion. Only anchor a unique statement.
fn statement(s: &str) -> bool {
    matches!(
        s.split_whitespace().next(),
        Some("return" | "throw" | "yield")
    )
}
fn attributed(original: &Rows, body: &Body, pos: Option<&Vec<u64>>) -> Result<Rows> {
    let result = rows(body, pos)?;
    if result.len() > original.len()
        && original
            .iter()
            .any(|(k, s)| statement(s) && result.get(k).is_some_and(|v| !statement(v)))
    {
        return edit(original, text(body).context("Missing source")?, &Set::new());
    }
    Ok(result)
}
fn edit(before: &Rows, output: &str, reserved: &Set<u64>) -> Result<Rows> {
    let keys: Vec<_> = before.keys().copied().collect();
    let a: Vec<_> = before.values().map(String::as_str).collect();
    let b: Vec<_> = output.split_inclusive('\n').collect();
    ensure!(
        a.len() + b.len() <= 30000,
        "File too large for line attribution"
    );
    let mut result = Rows::new();
    for op in capture_diff_slices(Algorithm::Patience, &a, &b) {
        let (left, right) = (op.old_range(), op.new_range());
        if left.len() == 1
            && right.len() > 1
            && statement(a[left.start])
            && a[left.start].split_whitespace().next() == b[right.end - 1].split_whitespace().next()
            && !b[right.start..right.end - 1].iter().any(|v| statement(v))
        {
            let anchor = keys[left.start];
            let low = left.start.checked_sub(1).map_or(0, |i| keys[i]);
            let step = (anchor - low) / right.len() as u64;
            ensure!(step > 1, "Row precision exhausted");
            for (j, line) in b[right.start..right.end - 1].iter().enumerate() {
                let floor = low + step * j as u64;
                let mut k = floor + step;
                while reserved.contains(&k) || k % STEP == 0 || result.contains_key(&k) {
                    k = floor + (k - floor) / 2;
                    ensure!(k > floor, "Row precision exhausted")
                }
                result.insert(k, line.to_string());
            }
            result.insert(anchor, b[right.end - 1].into());
            continue;
        }
        for (i, j) in left.clone().zip(right.clone()) {
            result.insert(keys[i], b[j].into());
        }
        let extra = right.len().saturating_sub(left.len());
        if extra == 0 {
            continue;
        }
        let low = left.end.checked_sub(1).map_or(0, |i| keys[i]);
        let high = keys
            .get(left.end)
            .copied()
            .unwrap_or_else(|| low.saturating_add(STEP));
        let step = (high - low) / (extra as u64 + 1);
        ensure!(step > 1, "Row precision exhausted");
        for (i, &line) in b[right.start + left.len()..right.end].iter().enumerate() {
            let floor = low + step * i as u64;
            let mut k = floor + step;
            while reserved.contains(&k) || k % STEP == 0 || result.contains_key(&k) {
                k = floor + (k - floor) / 2;
                ensure!(k > floor, "Row precision exhausted");
            }
            result.insert(k, line.to_string());
        }
    }
    Ok(result)
}
pub(super) struct Layer {
    pub key: String,
    pub base: Body,
    pub value: Body,
    pub owners: Set<String>,
    pub rows: Rows,
    pub original: Rows,
    reserved: Set<u64>,
    pub chapters: Option<document::Chapters>,
}
impl Layer {
    pub fn new(name: &str, base: Body) -> Result<Self> {
        let original = rows(&base, None)?;
        Ok(Self {
            key: name.into(),
            chapters: (base.is_none() && document::supported(name))
                .then(document::Chapters::default),
            value: base.clone(),
            base,
            owners: Set::new(),
            rows: original.clone(),
            reserved: original.keys().copied().collect(),
            original,
        })
    }
    pub fn apply(
        &mut self,
        author: &str,
        value: &Body,
        positions: Option<&Vec<u64>>,
    ) -> Result<()> {
        if value == &self.base {
            return Ok(());
        }
        if let Some(chapters) = self.chapters.as_mut() {
            self.value = chapters.apply(author, value, positions, self.owners.is_empty())?;
        } else if self.owners.is_empty() {
            self.value = value.clone();
            self.rows = attributed(&self.original, value, positions)?;
        } else {
            let mode = self.base.as_ref().context("Exclusive file change")?.1;
            ensure!(
                [&self.base, &self.value, value]
                    .iter()
                    .all(|v| text(v).is_some() && v.as_ref().unwrap().1 == mode),
                "Exclusive file change"
            );
            let other = attributed(&self.original, value, positions)?;
            let mut merged = self.rows.clone();
            for &k in self
                .original
                .keys()
                .chain(other.keys().filter(|k| !self.original.contains_key(k)))
            {
                change(
                    &self.key,
                    self.original.get(&k),
                    self.rows.get(&k),
                    other.get(&k),
                    &mut merged,
                    k,
                )?;
            }
            self.rows = merged;
            self.value = rendered(&self.rows, mode);
        }
        self.reserved.extend(self.rows.keys());
        self.owners.insert(author.to_owned());
        Ok(())
    }
    pub fn shared(&self, author: &str) -> bool {
        self.owners.iter().any(|x| x != author)
    }
    pub fn extract(&self, author: &mut Author, own: &Body, output: &Body) -> Result<Projection> {
        let shared = self.shared(&author.id);
        if let Some(doc) = &self.chapters {
            return doc.extract(author, &self.key, own, output, shared);
        }
        if [&self.base, own, &self.value, output]
            .iter()
            .any(|v| text(v).is_none())
        {
            ensure!(!shared, "Foreign file or structural change");
            return Ok(Projection::opaque(output));
        }
        let mode = output.as_ref().unwrap().1;
        ensure!(
            !shared || mode == self.value.as_ref().unwrap().1,
            "Shared executable mode"
        );
        let changed = edit(&self.rows, text(output).unwrap(), &self.reserved)?;
        let independent = attributed(&self.original, own, author.positions.get(&self.key))?;
        let mut result = independent.clone();
        for &k in self
            .rows
            .keys()
            .chain(changed.keys().filter(|k| !self.rows.contains_key(k)))
        {
            change(
                &self.key,
                self.rows.get(&k),
                independent.get(&k),
                changed.get(&k),
                &mut result,
                k,
            )?;
        }
        let body = rendered(&result, mode);
        ensure!(shared || body == *output, "Ambiguous line order");
        Ok(Projection {
            body,
            expected: output.clone(),
            positions: Some(result.keys().copied().collect()),
        })
    }
    // Two adjacent insertions may start with the same blank line and comment.
    // A textual diff can rotate that prefix across authors. In that case
    // require a *single* new block of immutable row IDs. Removing it must
    // reproduce the peer file, and adding it to base must reproduce the
    // author's exact bytes AND recorded row IDs, without editing any peer.
    fn inserted_block(&self, before: &Self, positions: Option<&[u64]>) -> Option<Body> {
        let positions = positions?;
        let mode = self.base.as_ref()?.1;
        if self.rows.len() <= before.rows.len()
            || self.value != rendered(&self.rows, mode)
            || before.value != rendered(&before.rows, mode)
        {
            return None;
        }
        let mut peers = before.rows.iter().peekable();
        let mut independent = self.original.clone();
        let mut ended = false;
        for (&k, line) in &self.rows {
            if peers.peek().is_some_and(|(key, _)| **key == k) {
                if peers.next()?.1 != line {
                    return None;
                }
                ended = independent.len() != self.original.len();
            } else if ended || independent.insert(k, line.clone()).is_some() {
                return None;
            }
        }
        if peers.next().is_some() || !independent.keys().eq(positions) {
            return None;
        }
        Some(rendered(&independent, mode))
    }
    fn prove(&self, sources: &Sources) -> Result<()> {
        if self.owners.len() < 2 {
            return Ok(());
        }
        for author in sources.keys() {
            let mut order: Vec<_> = std::iter::once(author)
                .chain(sources.keys().filter(|s| *s != author))
                .collect();
            for _ in 0..2 {
                let mut replay = Self::new(&self.key, self.base.clone())?;
                for task in &order {
                    let (body, pos) = &sources[*task];
                    if *task == author && replay.chapters.is_none() && !replay.owners.is_empty() {
                        let mut target = Author {
                            id: author.clone(),
                            ..Default::default()
                        };
                        let projected = replay.extract(&mut target, &self.base, &self.value)?;
                        ensure!(
                            projected.body == *body
                                || self.inserted_block(&replay, pos.as_deref()).as_ref()
                                    == Some(body),
                            "Joint change cannot be attributed to its author"
                        );
                    }
                    replay.apply(task, body, pos.as_ref())?;
                }
                ensure!(
                    replay.value == self.value,
                    "Owner views disagree on composition"
                );
                order.reverse();
            }
        }
        Ok(())
    }
}
pub(super) fn layers(
    node: &Node,
    members: &[Author],
    owner: &Author,
    base: &Inventory,
    prove: bool,
) -> Result<Layers> {
    let mut files = Map::<String, Sources>::new();
    for m in members {
        for (name, v) in &m.delta {
            let Some(key) = m.path_for(owner, name) else {
                continue;
            };
            if owner.id != m.id && (m.private.contains(name) || owner.private.contains(&key)) {
                continue;
            }
            let body = trees::read(node, &m.id, v.as_ref())?;
            files
                .entry(key)
                .or_default()
                .insert(m.id.clone(), (body, m.positions.get(name).cloned()));
        }
    }
    let assemble = |(key, sources): (String, Sources)| -> Result<(String, Layer)> {
        ensure!(!node.cancelled(), "Cancelled");
        let mut layer = Layer::new(&key, trees::read(node, &owner.id, base.get(&key))?)?;
        for (task, (body, pos)) in &sources {
            layer.apply(task, body, pos.as_ref())?;
        }
        if prove {
            layer.prove(&sources)?;
        }
        Ok((key, layer))
    };
    if files.len() < 2 {
        return files.into_iter().map(assemble).collect();
    }
    super::compute(node, || files.into_par_iter().map(assemble).collect())
}
pub(super) fn view(node: &Node, a: &Author, base: &Inventory, layers: &Layers) -> Result<Delta> {
    let mut result = a.delta.clone();
    for (k, l) in layers {
        if l.shared(&a.id) {
            trees::apply(&mut result, base, k, trees::seal(node, &a.id, &l.value)?);
        }
    }
    Ok(result)
}

#[cfg(test)]
mod row_tests {
    use super::*;
    #[test]
    fn adjacent_insertions_with_equal_comment_prefix_keep_their_owners() -> Result<()> {
        let body = |s: &str| Some((s.as_bytes().to_vec(), false));
        let base = body("class Example {\n  root() {\n    return 0\n  }\n}\n");
        let mut layer = Layer::new("example.ts", base.clone())?;
        let mut sources = Sources::new();
        for (name, value) in [("z", 1), ("a", 2)] {
            let insert = format!("\n  /**\n   * Value {value}\n   */\n  method{value}() {{\n    return {value}\n  }}\n");
            let append = |file: &Body| {
                body(&format!(
                    "{}{insert}}}\n",
                    text(file).unwrap().strip_suffix("}\n").unwrap()
                ))
            };
            let output = append(&layer.value);
            let mut author = Author {
                id: name.into(),
                ..Default::default()
            };
            let own = layer.extract(&mut author, &base, &output)?;
            assert_eq!(own.body, append(&base));
            layer.apply(name, &own.body, own.positions.as_ref())?;
            sources.insert(name.to_string(), (own.body, own.positions));
            assert_eq!(layer.value, output);
        }
        layer.prove(&sources)?;
        let mut peers = Layer::new("example.ts", base)?;
        let (other, pos) = &sources["a"];
        peers.apply("a", other, pos.as_ref())?;
        let (original, ids) = &sources["z"];
        assert_eq!(
            layer.inserted_block(&peers, ids.as_deref()).as_ref(),
            Some(original)
        );
        assert!(layer.inserted_block(&peers, pos.as_deref()).is_none());
        let mut tampered = ids.clone().unwrap();
        tampered[4] += 1;
        assert!(layer.inserted_block(&peers, Some(&tampered)).is_none());
        // A peer changed, even though the inserted author's positions are intact.
        *peers
            .rows
            .values_mut()
            .find(|s| s.contains("return 2"))
            .unwrap() = "    return 3\n".into();
        peers.value = rendered(&peers.rows, false);
        assert!(layer.inserted_block(&peers, ids.as_deref()).is_none());
        Ok(())
    }
    #[test]
    fn independent_declaration_and_wrapped_return() -> Result<()> {
        let body = |s: &str| Some((s.as_bytes().to_vec(), false));
        let base=body("  return { delayMs: Math.min(state.delayMs * 2, maxDelayMs), attempt: state.attempt + 1 }\n");
        let mut sources = Sources::new();
        for (id,s) in [
        ("a","  return { delayMs: Math.min(Math.max(Math.ceil(state.delayMs * 2), 1), maxDelayMs), attempt: state.attempt + 1 }\n"),
        ("b","  return { delayMs: Math.min(state.delayMs * 3, maxDelayMs), attempt: state.attempt + 1 }\n"),
        ("c","  const ceilingMs = Number.isFinite(maxDelayMs) && maxDelayMs > 0\n    ? Math.max(20, Math.floor(maxDelayMs))\n    : RETRY_BACKOFF_MAX_MS\n  return { delayMs: Math.min(state.delayMs * 2, ceilingMs), attempt: state.attempt + 1 }\n")
    ]{sources.insert(id.to_owned(),(body(s),None));}
        let mut layer = Layer::new("backoff.ts", base)?;
        for (k, (value, pos)) in &sources {
            layer.apply(k, value, pos.as_ref())?
        }
        layer.prove(&sources)?;
        assert!(text(&layer.value)
            .unwrap()
            .contains("Math.ceil(state.delayMs * 3), 1), ceilingMs"));
        Ok(())
    }
}
