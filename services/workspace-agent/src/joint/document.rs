//! New Markdown documents share a title. H2 sections belong to a single author.
//! Proposed changes to someone else's prose stay outside both publication trees.
use super::*;
use trees::Body;
use unicode_normalization::UnicodeNormalization;

pub(super) fn supported(name: &str) -> bool {
    let n = name.to_lowercase();
    n.ends_with(".md") || n.ends_with(".markdown")
}

pub(super) fn headings(text: &str, depth: usize) -> Result<Vec<(usize, usize, &str)>> {
    let mut found = vec![];
    let mut fence = "";
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let raw = line.trim_start_matches(' ');
        if line.len() - raw.len() <= 3 {
            let first = raw.as_bytes().first();
            let width = raw
                .as_bytes()
                .iter()
                .take_while(|c| Some(*c) == first)
                .count();
            let marker = raw.get(..width).unwrap_or("");
            if !fence.is_empty() {
                if marker.starts_with(fence) && raw[marker.len()..].trim().is_empty() {
                    fence = "";
                }
            } else if marker.starts_with("~~~") || marker.starts_with("```") {
                fence = marker;
            } else if marker.starts_with('#')
                && marker.len() <= depth
                && raw[marker.len()..].starts_with([' ', '\t'])
            {
                let title = raw[marker.len()..].trim();
                if !title.is_empty() {
                    found.push((offset, marker.len(), title));
                }
            }
        }
        offset += line.len();
    }
    ensure!(fence.is_empty(), "请先闭合 Markdown 代码块");
    Ok(found)
}
fn title_key(s: &str) -> String {
    s.nfkc()
        .flat_map(char::to_lowercase)
        .collect::<String>()
        .replace('ß', "ss")
        .replace('ς', "σ")
}
struct Document<'a> {
    title: &'a str,
    sections: Vec<(String, &'a str)>,
}
impl<'a> Document<'a> {
    fn parse(value: &'a Body) -> Result<Self> {
        let text = compose::text(value).context("共写文档应为 UTF-8 且不超过 1 MiB")?;
        ensure!(!value.as_ref().unwrap().1, "共写文档不能是可执行文件");
        let outline = headings(text, 2)?;
        ensure!(
            matches!(outline.first(), Some((0, 1, _))) && outline.iter().skip(1).all(|v| v.1 == 2),
            "请使用一个 # 文档标题，每个章节以 ## 开始"
        );
        let mut start = text.split_inclusive('\n').next().unwrap().len();
        ensure!(
            text[start..outline.get(1).map_or(text.len(), |v| v.0)]
                .trim()
                .is_empty(),
            "请将正文放入二级标题下"
        );
        let title = if outline.len() > 1 {
            &text[..start]
        } else {
            text
        };
        let mut names = Set::new();
        let mut sections = vec![];
        for (i, &(offset, _, heading)) in outline.iter().enumerate().skip(1) {
            let name = title_key(heading);
            ensure!(names.insert(name.clone()), "请使用不同的章节标题");
            let mut end = outline.get(i + 1).map_or(text.len(), |v| v.0);
            if end < text.len() {
                end = offset + text[offset..end].trim_end_matches(['\r', '\n']).len();
                end += if text[end..].starts_with("\r\n") {
                    2
                } else {
                    1
                };
            }
            sections.push((name, &text[start..end]));
            start = end;
        }
        Ok(Self { title, sections })
    }
    fn names(&self) -> Set<&str> {
        self.sections.iter().map(|v| v.0.as_str()).collect()
    }
}
fn pack(title: &str, parts: impl Iterator<Item = impl AsRef<str>>) -> Body {
    let mut body = title.to_owned();
    for part in parts {
        body.push_str(part.as_ref());
    }
    Some((body.into_bytes(), false))
}
#[derive(Default)]
pub(super) struct Chapters {
    pub title: Option<String>,
    pub parts: Map<String, (u64, String, String)>,
    ranks: Map<u64, String>,
}
impl Chapters {
    pub fn apply(
        &mut self,
        owner: &str,
        value: &Body,
        positions: Option<&Vec<u64>>,
        first: bool,
    ) -> Result<Body> {
        let Some(keys) = positions else {
            ensure!(first, "请先将共写内容拆成二级标题");
            return Ok(value.clone());
        };
        let doc = Document::parse(value)?;
        ensure!(
            first || self.title.as_deref() == Some(doc.title),
            "文档标题或格式不一致，请先读取最新文档"
        );
        self.title = Some(doc.title.to_owned());
        ensure!(doc.sections.len() == keys.len(), "章节索引失效");
        for ((name, block), &rank) in doc.sections.into_iter().zip(keys) {
            ensure!(
                self.parts
                    .insert(name, (rank, owner.to_owned(), block.to_owned()))
                    .is_none()
                    && self.ranks.insert(rank, block.to_owned()).is_none(),
                "章节已由其他任务编写，请先读取最新文档"
            );
        }
        let body = pack(doc.title, self.ranks.values());
        ensure!(body.as_ref().unwrap().0.len() <= MAX_TEXT, "合稿超过 1 MiB");
        Ok(body)
    }
}

pub(super) fn independent(a: &Author, before: &Body, after: &Body) -> Result<Option<Vec<u64>>> {
    let scoped = a.rules.iter().any(|r| !r["editorial"].is_null());
    let doc = match Document::parse(after) {
        Ok(doc) => doc,
        Err(_) if !scoped && a.document.is_none() => return Ok(None),
        Err(err) => return Err(err),
    };
    if scoped {
        ensure!(
            Document::parse(before)?.names() == doc.names(),
            "专家续写不能变更章节归属"
        );
    }
    Ok(Some(compose::sequence(doc.sections.len())?))
}

/// Resolve duplicate chapter titles only in an ephemeral editorial preview.
/// The independent files and their sealed revisions remain byte-for-byte intact.
pub(super) fn drafts(node: &Node, members: &mut [Author]) -> Result<()> {
    let mut originals = Map::<(String, String), (String, String)>::new();
    for member in members {
        let base = sessions::anchor(node, member)?;
        let mut remove = vec![];
        for (key, entry) in &mut member.delta {
            if !supported(key) || base.contains_key(key) || !member.positions.contains_key(key) {
                continue;
            }
            let body = trees::read(node, &member.id, entry.as_ref())?;
            let doc = Document::parse(&body)?;
            let mut keep = vec![];
            for (name, block) in &doc.sections {
                let location = (key.clone(), name.clone());
                let text = block.trim().split_once('\n').map_or("", |(_, s)| s.trim());
                if let Some((owner, old)) = originals.get(&location) {
                    ensure!(!text.is_empty() && !old.is_empty(), "章节正文为空");
                    member.proposals.insert(digest(&location),json!({"key":key,"owner":owner,"section":name,"original":old,"proposal":text}));
                } else {
                    originals.insert(location, (member.id.clone(), text.into()));
                    keep.push(*block);
                }
            }
            if keep.is_empty() {
                remove.push(key.clone());
            } else if keep.len() != doc.sections.len() {
                member
                    .positions
                    .insert(key.clone(), compose::sequence(keep.len())?);
                *entry = trees::seal(node, &member.id, &pack(doc.title, keep.into_iter()))?;
            }
        }
        for key in remove {
            member.delta.remove(&key);
        }
    }
    Ok(())
}
