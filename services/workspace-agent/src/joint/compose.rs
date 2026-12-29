//! Forward-only composition for review. Never used to publish a tool edit.
use super::*;
use rayon::prelude::*;
use similar::{capture_diff_slices, Algorithm};
use trees::Body;
pub(super) type Positions = Map<String, Vec<u64>>;
type Rows = Map<u64, String>;
type Sources = Map<String, (Body, Option<Vec<u64>>)>;
pub(super) type Layers = Map<String, Layer>;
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
pub(super) fn attributed(original: &Rows, body: &Body, pos: Option<&Vec<u64>>) -> Result<Rows> {
    if pos.is_none() && !original.is_empty() {
        if let Some(content) = text(body) {
            return edit(original, content, &Set::new());
        }
    }
    rows(body, pos)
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
        self.owners.insert(author.to_owned());
        Ok(())
    }
    fn prove(&self, sources: &Sources) -> Result<()> {
        if self.owners.len() > 1 {
            let mut reversed = Self::new(&self.key, self.base.clone())?;
            for (task, (body, pos)) in sources.iter().rev() {
                reversed.apply(task, body, pos.as_ref())?;
            }
            ensure!(self.value == reversed.value, "Order-dependent composition");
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
        // Independent drafts number their own chapters from one. Allocate
        // stable, distinct ranks only in this disposable preview.
        let mut sources = sources;
        if layer.chapters.is_some() && sources.len() > 1 {
            let mut offset = 0;
            for (_, positions) in sources.values_mut() {
                let slots = positions.as_mut().context("Missing chapter order")?;
                for rank in slots {
                    offset += 1;
                    *rank = offset;
                }
            }
        }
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
#[cfg(test)]
mod row_tests {
    use super::*;
    #[test]
    fn ambiguous_insertions_are_held_only_in_preview() -> Result<()> {
        let body = |s: &str| Some((s.as_bytes().to_vec(), false));
        let mut layer = Layer::new("example.ts", body("class Example {\n}\n"))?;
        let first = body("class Example {\n  first() {}\n}\n");
        layer.apply("a", &first, None)?;
        assert!(layer
            .apply("b", &body("class Example {\n  second() {}\n}\n"), None)
            .is_err());
        assert_eq!(layer.value, first);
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
