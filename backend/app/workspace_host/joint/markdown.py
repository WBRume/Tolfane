"""New Markdown documents use an explicit title and independently owned H2 sections."""

import re
import unicodedata
from fractions import Fraction

from .expression import Conflict

MAX_BYTES = 1024 * 1024
FENCE = re.compile(r"^ {0,3}(\x60{3,}|~{3,})")
HEADING = re.compile(r"^ {0,3}(#{1,6})[ \t]+(.+?)\s*$")


def supported(name: str) -> bool:
    return name.lower().endswith((".md", ".markdown"))


def headings(text: str, depth: int = 2):
    """Scan top-level ATX headings only. A code example cannot introduce an owner."""
    fence = ""
    offset = 0
    for line in text.splitlines(keepends=True):
        marker = FENCE.match(line)
        if fence:
            if marker and marker[1].startswith(fence) and not line[marker.end() :].strip():
                fence = ""
        elif marker:
            fence = marker[1]
        elif (match := HEADING.match(line)) and len(match[1]) <= depth:
            yield offset, len(match[1]), match[2]
        offset += len(line)
    if fence:
        raise Conflict("请先闭合 Markdown 代码块")


def parse(value):
    if not value or value[1] or len(value[0]) > MAX_BYTES or b"\0" in value[0]:
        raise Conflict("共写需要不超过 1 MiB 的 UTF-8 Markdown 普通文件")
    try:
        text = value[0].decode("utf-8")
    except UnicodeError as exc:
        raise Conflict("共写文档应为 UTF-8") from exc
    outline = list(headings(text))
    if not outline or outline[0][:2] != (0, 1) or any(level != 2 for _, level, _ in outline[1:]):
        raise Conflict("请使用一个 # 文档标题，每个章节以 ## 开始")
    first = text.splitlines(keepends=True)[0]
    if text[len(first) : outline[1][0] if len(outline) > 1 else None].strip():
        raise Conflict("请将正文放入二级标题下")
    blocks = {}
    start = len(first)
    for i, (offset, _, heading) in enumerate(outline[1:], 2):
        key = unicodedata.normalize("NFKC", heading).casefold().strip()
        if not key or key in blocks:
            raise Conflict("请使用不同的章节标题")
        end = outline[i][0] if i < len(outline) else len(text)
        if end < len(text):
            # Blank separator lines belong to the following section.
            body = text[offset:end].rstrip("\r\n")
            end = offset + len(body) + (2 if text.startswith("\r\n", offset + len(body)) else 1)
        blocks[key] = text[start:end]
        start = end
    if not blocks:
        first = text
    return first, blocks


def pack(title, sections):
    return (title + "".join(sections)).encode(), False


class Chapters:
    """The common title is the only copied content. Positions survive peer withdrawal."""

    def __init__(self, name):
        self.name = name
        self.base = self.value = None
        self.owners = set()
        self.rows = {}
        self.parts = {}
        self.title = ""

    def apply(self, author, value, positions):
        if value is None:
            return
        # A single author can use arbitrary Markdown, including front matter.
        if positions is None:
            if self.owners:
                raise Conflict("请先将共写内容拆成二级标题")
            self.owners.add(author)
            self.value = value
            return
        title, blocks = parse(value)
        if self.owners and self.title != title:
            raise Conflict("文档标题或格式不一致，请先读取最新文档")
        self.title = title
        for (key, block), rank in zip(blocks.items(), positions, strict=True):
            rank = Fraction(rank)
            if key in self.parts or rank in self.rows:
                raise Conflict("章节已由其他任务编写，请先读取最新文档")
            self.parts[key] = (rank, author, block)
            self.rows[rank] = block
        self.owners.add(author)
        self.value = pack(title, (self.rows[k] for k in sorted(self.rows)))
        if len(self.value[0]) > MAX_BYTES:
            raise Conflict("合稿超过 1 MiB")

    def validate_continuation(self, state, own, value):
        if not any("editorial" in r for r in state.get("rules", [])):
            return
        if set(parse(own)[1]) != set(parse(value)[1]):
            raise Conflict("专家续写只能修改已有章节，不能增删或转移章节")

    def separate(self, author, output):
        """Retain proposed rewrites outside the joint tree. Missing sections are never inferred."""
        if not self.parts or not self.owners - {author}:
            return output, []
        title, blocks = parse(output)
        proposals = []
        for key, (_, owner, old) in self.parts.items():
            if owner == author or key not in blocks or blocks[key] == old:
                continue
            before = old.lstrip().partition("\n")[2].strip()
            after = blocks[key].lstrip().partition("\n")[2].strip()
            if not before or not after or max(len(before), len(after)) > 6000:
                raise Conflict("无法定位改写，请保留原章节并拆分过长正文")
            if before != after:
                proposals.append({"section": key, "owner": owner, "original": before, "proposal": after})
            blocks[key] = old
        return pack(title, blocks.values()), proposals

    def extract(self, owner, own, positions, output):
        shared = self.owners - {owner}
        try:
            title, blocks = parse(output)
        except Conflict:
            if shared:
                raise
            return output, None
        if shared and title != self.title:
            raise Conflict("请保留共写文档的原始标题")
        peer_text = set()
        for key, (_, author, body) in self.parts.items():
            if author == owner:
                continue
            if blocks.get(key) != body:
                raise Conflict(f"请保留其他任务的章节《{key}》，只改写自己的章节")
            peer_text.add(body.lstrip().partition("\n")[2].strip())
        if not shared:
            return output, [str(i) for i in range(1, len(blocks) + 1)]
        # Allocate each run between its actual neighbours. Never renumber a peer.
        ranks = []
        mine = []
        pending = []
        last = Fraction(0)
        for key, block in [*blocks.items(), (None, None)]:
            part = self.parts.get(key)
            if key is not None and (not part or part[1] == owner):
                content = block.lstrip().partition("\n")[2].strip()
                if content and content in peer_text and (not part or part[2] != block):
                    raise Conflict("共写章节不能直接复制其他任务的整段正文")
                pending.append(block)
                continue
            bound = part[0] if part else last + len(pending) + 1
            if bound <= last:
                raise Conflict("不能调整其他任务的章节顺序")
            step = (bound - last) / (len(pending) + 1)
            for i, body in enumerate(pending, 1):
                rank = last + i * step
                if rank.denominator.bit_length() > 512:
                    raise Conflict("章节间距已耗尽")
                ranks.append(str(rank))
                mine.append(body)
            last = bound
            pending.clear()
        if not mine:
            return None, None
        return pack(title, mine), ranks
