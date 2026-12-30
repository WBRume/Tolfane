//! Compiled, source-preserving projection of expressions. An AST node consists
//! of interleaved untouched source slices and its named child expressions.
use super::*;
use regex::Regex;
use std::sync::LazyLock;
use tree_sitter::{Language, Node as Ast, Parser, Tree};
fn extension(path: &str) -> &str {
    path.rsplit_once('.').map_or("", |x| x.1)
}
fn grammar(ext: &str, text: &str) -> Result<Language> {
    Ok(match ext {
        "ts" | "mts" | "cts" => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        "tsx" => tree_sitter_typescript::LANGUAGE_TSX.into(),
        "js" | "jsx" | "mjs" | "cjs" => tree_sitter_javascript::LANGUAGE.into(),
        "java" => tree_sitter_java::LANGUAGE.into(),
        "kt" | "kts" => tree_sitter_kotlin_ng::LANGUAGE.into(),
        "cs" => tree_sitter_c_sharp::LANGUAGE.into(),
        "go" => tree_sitter_go::LANGUAGE.into(),
        "py" => tree_sitter_python::LANGUAGE.into(),
        "php" if text.contains("<?") => tree_sitter_php::LANGUAGE_PHP.into(),
        "php" => tree_sitter_php::LANGUAGE_PHP_ONLY.into(),
        "vue" => tree_sitter_html::LANGUAGE.into(),
        _ => bail!("Unsupported grammar"),
    })
}
pub(super) fn supports(path: &str) -> bool {
    grammar(&extension(path).to_ascii_lowercase(), "").is_ok()
}
fn parse(ext: &str, text: &str) -> Result<Tree> {
    let mut parser = Parser::new();
    parser.set_language(&grammar(ext, text)?)?;
    let tree = parser.parse(text, None).context("Incomplete parse")?;
    ensure!(!tree.root_node().has_error(), "Invalid syntax");
    Ok(tree)
}
fn named(n: Ast<'_>) -> Vec<Ast<'_>> {
    let mut c = n.walk();
    n.named_children(&mut c).collect()
}
fn nodes(root: Ast<'_>) -> impl Iterator<Item = Ast<'_>> {
    let mut queue = vec![root];
    std::iter::from_fn(move || {
        let n = queue.pop()?;
        queue.extend(named(n));
        Some(n)
    })
}
fn src<'a>(n: Ast<'_>, source: &'a str) -> &'a str {
    &source[n.byte_range()]
}
fn visit(path: &str, text: &str, mut f: impl FnMut(Ast<'_>, &str, usize)) -> Result<()> {
    let ext = extension(path).to_ascii_lowercase();
    let tree = parse(&ext, text)?;
    if ext != "vue" {
        f(tree.root_node(), text, 0);
        return Ok(());
    }
    static LANG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"\blang\s*=\s*['"]([^'"]+)['"]"#).unwrap());
    static EXPR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)\{\{(.*?)\}\}").unwrap());
    for n in nodes(tree.root_node()) {
        if n.kind() == "script_element" {
            let tag = src(n.named_child(0).context("Missing tag")?, text);
            let lang = LANG.captures(tag);
            let lang = lang.as_ref().map_or("js", |v| &v[1]);
            ensure!(
                matches!(lang, "js" | "ts" | "tsx" | "jsx"),
                "Unsupported script language"
            );
            for body in named(n).into_iter().filter(|x| x.kind() == "raw_text") {
                let script = src(body, text);
                f(
                    parse(lang, script)?.root_node(),
                    script,
                    body.start_position().row,
                );
            }
        } else if n.kind() == "element" && src(n, text).starts_with("<template") {
            for cap in EXPR.captures_iter(src(n, text)) {
                let expr = format!("({})", &cap[1]);
                f(
                    parse("ts", &expr)?.root_node(),
                    &expr,
                    n.start_position().row
                        + src(n, text)[..cap.get(1).unwrap().start()]
                            .matches('\n')
                            .count(),
                );
            }
        }
    }
    Ok(())
}
pub(super) fn validate(path: &str, text: &str) -> Result<()> {
    visit(path, text, |_, _, _| {})
}
#[derive(Default)]
pub(super) struct Facts {
    pub writes: Set<String>,
    pub reads: Set<String>,
    pub provides: Set<String>,
    pub calls: Set<String>,
    pub exports: Option<Set<String>>,
}
fn method(kind: &str) -> bool {
    matches!(
        kind,
        "function_declaration"
            | "method_declaration"
            | "method_definition"
            | "function_definition"
            | "class_declaration"
            | "class_definition"
    )
}
fn call(kind: &str) -> bool {
    matches!(
        kind,
        "call"
            | "call_expression"
            | "method_invocation"
            | "function_call_expression"
            | "invocation_expression"
    )
}
// Keep Python's direct import identity. A fallback declared in a caller,
// an unrelated property or a same-named local helper is not its provider.
pub(super) fn python_references(text: &str, changed: &Set<String>) -> Result<Set<String>> {
    let tree = parse("py", text)?;
    let mut refs = Set::new();
    let mut modules = Map::new();
    for stmt in nodes(tree.root_node()) {
        let source = match stmt.kind() {
            "import_from_statement" => stmt.child_by_field_name("module_name"),
            "import_statement" => None,
            _ => continue,
        };
        let mut cursor = stmt.walk();
        for item in stmt.children_by_field_name("name", &mut cursor) {
            let name = src(item.child_by_field_name("name").unwrap_or(item), text);
            let alias = item
                .child_by_field_name("alias")
                .map(|n| src(n, text))
                .unwrap_or(name);
            let short = |s: &str| s.rsplit('.').next().unwrap_or_default().to_owned();
            if let Some(from) = source {
                if changed.contains(name) || changed.contains(alias) {
                    refs.insert(format!("{}::{name}", short(src(from, text))));
                }
            } else {
                modules.insert(alias, short(name));
            }
        }
    }
    for attr in nodes(tree.root_node()).filter(|n| n.kind() == "attribute") {
        let Some((prefix, name)) = src(attr, text).rsplit_once('.') else {
            continue;
        };
        if changed.contains(name) {
            if let Some(module) = modules.get(prefix) {
                refs.insert(format!("{module}::{name}"));
            }
        }
    }
    Ok(refs)
}

// Identify the actual callable in the common source. An enclosing class,
// another overload or a same-named method in a different class is not a hit.
pub(super) fn same_callable(path: &str, base: &str, left: &str, right: &str) -> Result<bool> {
    use similar::{capture_diff_slices, Algorithm, DiffTag};
    if base.is_empty()
        || [base, left, right]
            .iter()
            .any(|s| s.lines().take(12001).count() > 12000)
    {
        return Ok(false);
    }
    let lines: Vec<_> = base.split_inclusive('\n').collect();
    let mut offsets = vec![0];
    for line in &lines {
        offsets.push(offsets.last().unwrap() + line.len());
    }
    let edits = |text: &str| {
        let target: Vec<_> = text.split_inclusive('\n').collect();
        let mut ranges = vec![];
        for op in capture_diff_slices(Algorithm::Patience, &lines, &target) {
            if op.tag() == DiffTag::Equal {
                continue;
            }
            let old = op.old_range();
            let lo = offsets[old.start];
            let hi = offsets[old.end];
            let before = &base.as_bytes()[lo..hi];
            let after = target[op.new_range()].concat();
            let common = before
                .iter()
                .copied()
                .zip(after.bytes())
                .take_while(|(a, b)| a == b)
                .count();
            let rest = before[common..]
                .iter()
                .rev()
                .copied()
                .zip(after.as_bytes()[common..].iter().rev().copied())
                .take_while(|(a, b)| a == b)
                .count();
            ranges.push(lo + common..hi - rest);
        }
        ranges
    };
    let (x, y) = (edits(left), edits(right));
    let mut hit = false;
    visit(path, base, |root, code, _| {
        // Vue template expressions use a synthetic parse buffer, not a source span.
        let Some(offset) = (code.as_ptr() as usize).checked_sub(base.as_ptr() as usize) else {
            return;
        };
        if offset > base.len() || code.len() > base.len() - offset {
            return;
        }
        for n in nodes(root).filter(|n| {
            matches!(
                n.kind(),
                "function_declaration"
                    | "method_declaration"
                    | "method_definition"
                    | "function_definition"
                    | "constructor_declaration"
                    | "arrow_function"
                    | "function_expression"
                    | "function_item"
                    | "generator_function_declaration"
            )
        }) {
            let a = offset + n.start_byte();
            let b = offset + n.end_byte();
            if [&x, &y]
                .iter()
                .all(|ranges| ranges.iter().any(|r| r.start < b && r.end > a))
            {
                hit = true;
                break;
            }
        }
    })?;
    Ok(hit)
}

pub(super) fn facts(path: &str, text: &str, rows: Option<&Set<usize>>) -> Result<Facts> {
    let mut facts = Facts::default();
    if !supports(path) || text.is_empty() {
        return Ok(facts);
    }
    visit(path, text, |root, code, offset| {
        static IMPORT_IDENT: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"[A-Za-z_$][A-Za-z0-9_$]*").unwrap());
        let mut imported = Set::new();
        for import in nodes(root).filter(|n| n.kind() == "import_statement") {
            let raw = src(import, code);
            let clause = raw.split_once("from").map_or(raw, |(head, _)| head);
            for name in IMPORT_IDENT.find_iter(clause).map(|m| m.as_str()) {
                if !matches!(name, "import" | "type" | "as") {
                    imported.insert(name.to_owned());
                    facts.reads.insert(name.to_owned());
                }
            }
        }
        if matches!(
            extension(path),
            "ts" | "js" | "jsx" | "tsx" | "mts" | "cts" | "cjs" | "mjs"
        ) && named(root)
            .iter()
            .any(|n| matches!(n.kind(), "import_statement" | "export_statement"))
        {
            let mut exports = Set::new();
            for statement in named(root)
                .into_iter()
                .filter(|n| n.kind() == "export_statement")
            {
                for child in named(statement) {
                    let entries = if matches!(
                        child.kind(),
                        "lexical_declaration" | "variable_declaration" | "export_clause"
                    ) {
                        named(child)
                    } else {
                        vec![child]
                    };
                    for entry in entries {
                        if let Some(name) = entry
                            .child_by_field_name("alias")
                            .or_else(|| entry.child_by_field_name("name"))
                        {
                            exports.insert(src(name, code).to_string());
                        }
                    }
                }
            }
            facts.exports = Some(exports);
        }
        for node in nodes(root) {
            let start = node.start_position().row + offset + 1;
            if method(node.kind())
                && rows.is_none_or(|r| {
                    r.range(start..=node.end_position().row + offset + 1)
                        .next()
                        .is_some()
                })
            {
                if let Some(n) = node.child_by_field_name("name") {
                    facts.provides.insert(src(n, code).to_string());
                }
            }
            if rows.is_some_and(|r| !r.contains(&start)) {
                continue;
            }
            if call(node.kind()) {
                if let Some(n) = node
                    .child_by_field_name("name")
                    .or_else(|| node.child_by_field_name("function"))
                    .or_else(|| node.named_child(0))
                {
                    facts.calls.insert(
                        src(n, code)
                            .rsplit('.')
                            .next()
                            .unwrap_or_default()
                            .to_string(),
                    );
                }
            }
            if !matches!(
                node.kind(),
                "identifier"
                    | "type_identifier"
                    | "variable_name"
                    | "property_identifier"
                    | "field_identifier"
                    | "simple_identifier"
            ) {
                continue;
            }
            let name = src(node, code).to_string();
            if let Some(p) = node.parent() {
                if p.kind().contains("import") {
                    facts.reads.insert(name.clone());
                }
                let written = (!call(p.kind()) && p.child_by_field_name("name") == Some(node))
                    || p.kind().contains("import")
                    || matches!(p.kind(), "variable_declaration" | "short_var_declaration")
                    || (p.kind().contains("assignment")
                        && p.child_by_field_name("left") == Some(node));
                if written {
                    facts.writes.insert(name);
                } else {
                    facts.reads.insert(name);
                }
            }
        }
        facts.writes.retain(|name| !imported.contains(name));
    })?;
    Ok(facts)
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct Part {
    kind: String,
    gaps: Vec<String>,
    children: Vec<Part>,
}
impl Part {
    fn render(&self) -> String {
        let mut text = self.gaps[0].clone();
        for (child, gap) in self.children.iter().zip(&self.gaps[1..]) {
            text.push_str(&child.render());
            text.push_str(gap);
        }
        text
    }
    fn shape(&self, other: &Self) -> bool {
        self.kind == other.kind && self.gaps == other.gaps
    }
    fn container(&self) -> bool {
        call(&self.kind)
            || matches!(
                self.kind.as_str(),
                "argument"
                    | "value_argument"
                    | "parenthesized_expression"
                    | "argument_list"
                    | "arguments"
                    | "value_arguments"
            )
    }
    fn parse(n: Ast<'_>, code: &str, depth: usize) -> Result<Self> {
        ensure!(depth < 96, "Expression too deep");
        let kind = n.kind();
        ensure!(
            !matches!(
                kind,
                "assignment_expression"
                    | "assignment"
                    | "augmented_assignment_expression"
                    | "assignment_statement"
                    | "update_expression"
                    | "prefix_update_expression"
                    | "postfix_update_expression"
                    | "arrow_function"
                    | "lambda_expression"
                    | "function_expression"
                    | "unary_update_expression"
                    | "annotated_lambda"
                    | "await_expression"
                    | "yield_expression"
                    | "postfix_unary_expression"
                    | "object_creation_expression"
                    | "new_expression"
                    | "throw_expression"
                    | "spread_element"
                    | "lambda_literal"
                    | "subscript_expression"
                    | "element_access_expression"
                    | "index_expression"
                    | "regex"
                    | "comment"
                    | "line_comment"
                    | "block_comment"
                    | "import_statement"
                    | "attribute"
                    | "subscript"
                    | "named_expression"
                    | "lambda"
                    | "await"
                    | "yield"
                    | "dictionary_splat"
                    | "list_splat"
                    | "keyword_argument"
                    | "list_comprehension"
                    | "generator_expression"
            ) && !kind.ends_with("_call"),
            "Effectful operation"
        );
        let mut children = named(n);
        if matches!(kind, "unary_expression" | "prefix_unary_expression") {
            let s = src(n, code);
            ensure!(
                !["++", "--", "delete"].iter().any(|k| s.starts_with(k)),
                "Effectful operation"
            );
        }
        if matches!(
            kind,
            "member_expression"
                | "member_access_expression"
                | "field_access"
                | "selector_expression"
                | "navigation_expression"
        ) {
            for c in &children {
                Self::parse(*c, code, depth + 1)?;
            }
            children.clear();
        }
        if call(kind) {
            children
                .retain(|x| matches!(x.kind(), "argument_list" | "arguments" | "value_arguments"));
            static PURE: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r"^(?:(?:Math|MathF|Number|Double|Integer|StrictMath)\.)?(?:abs|min|max|round|floor|ceil|trunc|isFinite|isNaN|Min|Max|Round|Ceiling|Floor|Abs|minOf|maxOf)$").unwrap()
            });
            ensure!(
                children.len() == 1
                    && PURE.is_match(code[n.start_byte()..children[0].start_byte()].trim()),
                "Opaque call"
            );
        }
        let mut gaps = vec![];
        let mut terms = vec![];
        let mut start = n.start_byte();
        for c in children {
            gaps.push(code[start..c.start_byte()].to_string());
            terms.push(Self::parse(c, code, depth + 1)?);
            start = c.end_byte();
        }
        gaps.push(code[start..n.end_byte()].to_string());
        Ok(Self {
            kind: kind.to_owned(),
            gaps,
            children: terms,
        })
    }
    fn anchors(&self, other: &Self) -> Vec<Vec<usize>> {
        if self.shape(other) {
            return vec![vec![]];
        }
        let mut paths = vec![];
        if self.container() {
            for (i, n) in self.children.iter().enumerate() {
                for mut p in n.anchors(other) {
                    p.insert(0, i);
                    paths.push(p)
                }
            }
        }
        paths
    }
    fn scaled(&self, operand: &Self) -> Vec<usize> {
        if operand.kind != "binary_expression" {
            return vec![];
        }
        let mut path = vec![];
        let mut n = self;
        while n != operand {
            let unary = n.container() && n.children.len() == 1;
            let scale = n.kind == "binary_expression"
                && n.children.len() == 2
                && matches!(n.gaps[1].trim(), "*" | "/")
                && n.children[1].render().parse::<u64>().is_ok_and(|v| v > 0);
            if !unary && !scale {
                return vec![];
            }
            path.push(0);
            n = &n.children[0];
        }
        path
    }
    fn descend(&self, path: &[usize], base: &Self, inner: &Self) -> Result<Self> {
        if let Some((&i, rest)) = path.split_first() {
            let mut clone = self.clone();
            clone.children[i] = self.children[i].descend(rest, base, inner)?;
            Ok(clone)
        } else {
            Self::merge(base, self, inner)
        }
    }
    fn unwrap(&self, path: &[usize], outer: &Self, inner: &Self) -> Result<Self> {
        let (mut a, mut b) = (self, inner);
        for &i in path {
            ensure!(
                a.shape(b)
                    && a.children
                        .iter()
                        .zip(&b.children)
                        .enumerate()
                        .all(|(j, (x, y))| i == j || x == y),
                "Wrapper also changed"
            );
            a = &a.children[i];
            b = &b.children[i];
        }
        Self::merge(a, outer, b)
    }
    fn merge(base: &Self, left: &Self, right: &Self) -> Result<Self> {
        if base == left {
            return Ok(right.clone());
        }
        if base == right {
            return Ok(left.clone());
        }
        for (outer, inner) in [(left, right), (right, left)] {
            if !inner.shape(base) {
                continue;
            }
            let path = outer.scaled(base);
            if !path.is_empty() {
                return outer.descend(&path, base, inner);
            }
            let path = base.scaled(outer);
            if !path.is_empty() {
                return base.unwrap(&path, outer, inner);
            }
        }
        if base.shape(left) && base.shape(right) {
            let mut result = base.clone();
            for (i, child) in result.children.iter_mut().enumerate() {
                *child = Self::merge(&base.children[i], &left.children[i], &right.children[i])?;
            }
            return Ok(result);
        }
        for (outer, inner) in [(left, right), (right, left)] {
            if !inner.shape(base) {
                continue;
            }
            let paths = outer.anchors(base);
            if paths.len() == 1 && !paths[0].is_empty() && !base.children.is_empty() {
                return outer.descend(&paths[0], base, inner);
            }
            let paths = base.anchors(outer);
            if paths.len() == 1 && !paths[0].is_empty() && !outer.children.is_empty() {
                return base.unwrap(&paths[0], outer, inner);
            }
        }
        bail!("Competing expression changes")
    }
}

fn line(path: &str, raw: &str) -> Result<Part> {
    ensure!(!raw.is_empty() && raw.len() <= 8192, "Invalid source row");
    let mut ext = extension(path).to_lowercase();
    let mut before = "";
    let mut after = "";
    let mut body = raw;
    if ext == "vue" {
        ext = "ts".to_owned();
        if let Some((head, expr)) = raw.split_once("{{") {
            let (expression, tail) = expr.split_once("}}").context("Missing template end")?;
            ensure!(
                !head.contains(['{', '}'])
                    && !tail.contains(['{', '}'])
                    && !expression.contains(['{', '}']),
                "Ambiguous template"
            );
            before = &raw[..head.len() + 2];
            after = &raw[raw.len() - tail.len() - 2..];
            body = expression;
        }
    }
    let (prefix, suffix) = match ext.as_str() {
        "java" => ("class C { Object f(){\n", "\n}}"),
        "cs" => ("class C { object F(){\n", "\n}}"),
        "go" => ("package p\nfunc f(){\n", "\n}"),
        "kt" | "kts" => ("fun f(){\n", "\n}"),
        "php" => ("function f(){\n", "\n}"),
        "py" => ("def f():\n    ", "\n"),
        _ if !before.is_empty() => ("function f(){ return ", "\n}"),
        _ => ("function f(){\n", "\n}"),
    };
    let code = format!("{prefix}{body}{suffix}");
    let tree = parse(&ext, &code)?;
    let root = tree.root_node();
    let returns: Vec<_> = nodes(root)
        .filter(|n| matches!(n.kind(), "return_statement" | "return_expression"))
        .collect();
    let expr = if returns.len() == 1 {
        let statement = returns[0];
        let contents = src(statement, &code);
        let rest = body.trim().trim_end_matches(';');
        if before.is_empty() {
            ensure!(
                rest == contents.trim().trim_end_matches(';')
                    || (ext == "py"
                        && rest
                            .strip_prefix(contents)
                            .is_some_and(|s| s.trim().starts_with('#'))),
                "Additional statements"
            );
        }
        statement.named_child(0).context("Missing expression")?
    } else {
        let decls: Vec<_> = nodes(root)
            .filter(|n| matches!(n.kind(), "variable_declarator" | "assignment"))
            .collect();
        ensure!(decls.len() == 1, "Expected one declaration");
        let expr = decls[0]
            .child_by_field_name("value")
            .or_else(|| decls[0].child_by_field_name("right"))
            .context("Missing initializer")?;
        if expr.kind() == "arrow_function" {
            expr.child_by_field_name("body").context("Missing body")?
        } else {
            expr
        }
    };
    let start = prefix.len();
    let end = start + body.len();
    ensure!(
        expr.start_byte() >= start && expr.end_byte() <= end && expr.kind() != "statement_block",
        "Expression boundary"
    );
    let head = &code[start..expr.start_byte()];
    let tail = &code[expr.end_byte()..end];
    ensure!(
        !head.contains([';', '{', '}', '\n'])
            && !head.contains("/*")
            && !head.contains("//")
            && (matches!(tail.trim(), "" | ";") || (ext == "py" && tail.trim().starts_with('#'))),
        "Ambiguous expression"
    );
    Ok(Part {
        kind: "row".into(),
        gaps: vec![format!("{before}{head}"), format!("{tail}{after}")],
        children: vec![Part::parse(expr, &code, 0)?],
    })
}
pub fn merge(path: &str, base: &str, left: &str, right: &str) -> Result<String> {
    if base == right {
        return Ok(left.into());
    }
    if base == left {
        return Ok(right.into());
    }
    if !supports(path) {
        bail!("Overlapping lines")
    }
    let [base, left, right] = [line(path, base)?, line(path, left)?, line(path, right)?];
    ensure!(
        base.shape(&left) && base.shape(&right),
        "Changed declaration or template boundary"
    );
    let combined = Part::merge(&base, &left, &right)?;
    let result = combined.render();
    ensure!(
        line(path, &result)? == combined,
        "Expression changed binding"
    );
    Ok(result)
}
#[cfg(test)]
pub(super) fn rebase(
    path: &str,
    base: &str,
    current: &str,
    edited: &str,
) -> Result<(String, usize)> {
    ensure!(
        [base, current, edited]
            .iter()
            .all(|t| t.len() <= 1024 * 1024),
        "Expression size exceeded"
    );
    let mut old: Vec<_> = base.split_inclusive('\n').collect();
    let (now, after): (Vec<_>, Vec<_>) = (
        current.split_inclusive('\n').collect(),
        edited.split_inclusive('\n').collect(),
    );
    ensure!(
        old.len() == now.len() && old.len() == after.len(),
        "Structural source edit"
    );
    let differences: Vec<_> = (0..old.len())
        .filter(|&i| old[i] != now[i] || old[i] != after[i])
        .collect();
    ensure!(differences.len() == 1, "Expected one source edit");
    let i = differences[0];
    let original = old[i];
    let merged = merge(path, original, now[i], after[i])?;
    ensure!(
        merge(path, now[i], &merged, original)? == after[i]
            && merge(path, after[i], &merged, original)? == now[i],
        "Non-invertible edit"
    );
    old[i] = &merged;
    Ok((old.concat(), i))
}

// Both inputs originate at base. Keep an independent change if it composes
// with the selected version. At a competing leaf only the selected author
// keeps that operation. No subtraction from a synthetic shared version.
fn retained(base: &Part, chosen: &Part, own: &Part) -> Part {
    if chosen == base || own == base || Part::merge(base, chosen, own).is_ok() {
        return own.clone();
    }
    if base.shape(chosen) && base.shape(own) {
        let mut out = base.clone();
        for (i, p) in out.children.iter_mut().enumerate() {
            *p = retained(&base.children[i], &chosen.children[i], &own.children[i]);
        }
        return out;
    }
    // The wrapper belongs to the task that introduced it. If exactly one
    // inner expression maps to base, only resolve the competing operand.
    if chosen.shape(base) {
        let paths = own.anchors(base);
        if paths.len() == 1 && !paths[0].is_empty() {
            let mut out = own.clone();
            let mut branch = &mut out;
            for &idx in &paths[0] {
                branch = &mut branch.children[idx];
            }
            *branch = retained(base, chosen, branch);
            return out;
        }
    }
    base.clone()
}

pub(super) fn decision(
    path: &str,
    base: &str,
    rows: &Map<String, String>,
    winner: &str,
) -> Result<(String, Map<String, String>)> {
    let selected = &rows[winner];
    let mut projected = Map::from([(winner.to_owned(), selected.clone())]);
    let mut result = selected.clone();
    for (id, row) in rows.iter().filter(|(k, _)| k.as_str() != winner) {
        let own = match (line(path, base), line(path, &result), line(path, row)) {
            (Ok(b), Ok(c), Ok(o)) => retained(&b, &c, &o).render(),
            _ => base.to_owned(),
        };
        result = merge(path, base, &result, &own)?;
        projected.insert(id.clone(), own);
    }
    Ok((result, projected))
}
