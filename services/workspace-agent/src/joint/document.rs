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
fn prose(s: &str) -> &str {
    s.trim_start().split_once('\n').map_or("", |x| x.1.trim())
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
    pub fn extract(
        &self,
        owner: &mut Author,
        key: &str,
        own: &Body,
        output: &Body,
        shared: bool,
    ) -> Result<compose::Projection> {
        let doc = match Document::parse(output) {
            Ok(d) => d,
            Err(e)
                if shared
                    || owner.document.is_some()
                    || owner.rules.iter().any(|r| !r["editorial"].is_null()) =>
            {
                return Err(e)
            }
            Err(_) => return Ok(compose::Projection::opaque(output)),
        };
        if owner.rules.iter().any(|r| !r["editorial"].is_null()) {
            let own = Document::parse(own)?;
            let mine: Set<_> = doc
                .names()
                .into_iter()
                .filter(|n| self.parts.get(*n).is_none_or(|v| v.1 == owner.id))
                .collect();
            ensure!(
                own.names() == mine,
                "专家续写只能修改已有章节，不能增删或转移章节"
            );
        }
        if !shared {
            return Ok(compose::Projection {
                body: output.clone(),
                expected: output.clone(),
                positions: Some(compose::sequence(doc.sections.len())?),
            });
        }
        ensure!(
            self.title.as_deref() == Some(doc.title),
            "请保留共写文档的原始标题"
        );
        let mut peers = Set::new();
        let mut sections = doc.sections;
        for (name, (_, task, old)) in &self.parts {
            if task == &owner.id {
                continue;
            }
            let block = &mut sections
                .iter_mut()
                .find(|v| v.0 == *name)
                .with_context(|| format!("请保留其他任务的章节《{name}》"))?
                .1;
            let before = prose(old);
            peers.insert(before);
            if *block != old {
                let after = prose(block);
                ensure!(
                    !before.is_empty()
                        && !after.is_empty()
                        && before.chars().count().max(after.chars().count()) <= 6000,
                    "无法定位改写，请保留原章节并拆分过长正文"
                );
                if before != after {
                    ensure!(owner.rules.is_empty(), "专家续写不能改写其他任务的正文");
                    owner.proposals.insert(digest(&(key,name)),json!({"key":key,"owner":task,"section":name,"original":before,"proposal":after}));
                }
                *block = old;
            }
        }
        let mut mine = vec![];
        let mut ranks = vec![];
        let mut last = 0;
        for item in sections.iter().map(Some).chain([None]) {
            let part = item.and_then(|v| self.parts.get(&v.0));
            if let Some((_, block)) = item.filter(|_| part.is_none_or(|v| v.1 == owner.id)) {
                ensure!(
                    prose(block).is_empty()
                        || !peers.contains(prose(block))
                        || part.is_some_and(|v| v.2 == *block),
                    "共写章节不能直接复制其他任务的整段正文"
                );
                mine.push(*block);
                continue;
            }
            let count = (mine.len() - ranks.len()) as u64 + 1;
            let bound = if let Some(v) = part {
                v.0
            } else {
                STEP.checked_mul(count)
                    .and_then(|b| b.checked_add(last))
                    .context("章节间距已耗尽")?
            };
            ensure!(
                bound > last && bound - last >= count,
                "不能调整其他任务的章节顺序"
            );
            let step = (bound - last) / count;
            ranks.extend((1..count).map(|i| last + i * step));
            last = bound;
        }
        let expected = pack(doc.title, sections.iter().map(|v| v.1));
        if mine.is_empty() {
            return Ok(compose::Projection {
                body: None,
                expected,
                positions: None,
            });
        }
        Ok(compose::Projection {
            body: pack(doc.title, mine.into_iter()),
            expected,
            positions: Some(ranks),
        })
    }
}
