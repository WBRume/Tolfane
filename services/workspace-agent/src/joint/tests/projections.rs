use super::*;
const ORDERS: [[usize; 3]; 6] = [
    [0, 1, 2],
    [0, 2, 1],
    [1, 0, 2],
    [1, 2, 0],
    [2, 0, 1],
    [2, 1, 0],
];
#[test]
fn all_languages_and_permutations() -> Result<()> {
    let cases = [
        (
            "row.tsx",
            "function Row(){\n%s\nreturn label\n}",
            "const label = <span>{%s}</span>",
        ),
        (
            "math.ts",
            "%s",
            "const delta = (amount: number, tax: number) => %s",
        ),
        (
            "Quote.java",
            "class Quote { int f(int amount,int tax){\n%s\nreturn value;\n}}",
            "int value = %s;",
        ),
        (
            "Pricing.java",
            "class Pricing { int f(int amount, int tax){\n%s\n}}",
            "return %s;",
        ),
        (
            "pricing.ts",
            "const f = (amount:number,tax:number) => {\n%s\n}",
            "return %s",
        ),
        ("pricing.js", "function f(amount,tax){\n%s\n}", "return %s"),
        (
            "price.tsx",
            "function F(){\n%s\n}",
            "return <span>{%s}</span>",
        ),
        (
            "price.jsx",
            "function F(){\n%s\n}",
            "return <span>{%s}</span>",
        ),
        (
            "Price.vue",
            "<script lang=\"ts\" setup>\nfunction f(){\n%s\n}\n</script>",
            "return %s",
        ),
        (
            "Price.vue",
            "<template>\n%s\n</template>",
            "<div>{{ %s }}</div>",
        ),
        (
            "price.go",
            "package p\nfunc f(amount,tax int) int {\n%s\n}",
            "return %s",
        ),
        (
            "Price.kt",
            "fun f(amount:Int,tax:Int): Int {\n%s\n}",
            "return %s",
        ),
        (
            "Price.cs",
            "class Pricing { int F(int amount,int tax){\n%s\n}}",
            "return %s;",
        ),
        (
            "Price.php",
            "<?php function f($amount,$tax) {\n%s\n}",
            "return %s;",
        ),
        (
            "price.py",
            "def price(amount,tax):\n    %s\n",
            "return %s  # unchanged",
        ),
    ];
    for (path, container, stmt) in cases {
        let source = |expr: &str| {
            let text = if path.ends_with(".php") {
                expr.replace("tax", "$tax").replace("amount", "$amount")
            } else {
                expr.to_owned()
            };
            container.replace("%s", &stmt.replace("%s", &text))
        };
        let base = source("amount - tax + 1");
        let changes = [
            source("(amount * 2) - tax + 1"),
            source("amount - (tax / 2) + 1"),
            source("amount - tax + 3"),
        ];
        let joint = source("(amount * 2) - (tax / 2) + 3");
        syntax::validate(path, &joint).context(path)?;
        for [a, b, c] in ORDERS {
            let mut layer = compose::Layer::new(path, body(&base))?;
            layer.apply("A", &body(&changes[a]), None)?;
            layer.apply("B", &body(&changes[b]), None).context(path)?;
            assert_eq!(
                syntax::rebase(
                    path,
                    &base,
                    compose::text(&layer.value).unwrap(),
                    &changes[c]
                )
                .context(path)?
                .0,
                joint
            );
            assert_eq!(
                layer
                    .extract(&mut author("C"), &body(&base), &body(&joint))
                    .context(path)?
                    .body,
                body(&changes[c])
            );
            layer.apply("C", &body(&changes[c]), None)?;
            assert_eq!(layer.value, body(&joint));
        }
        assert!(syntax::rebase(
            path,
            &base,
            &source("amount * tax + 1"),
            &source("amount / tax + 1")
        )
        .is_err());
    }
    Ok(())
}
#[test]
fn expression_rebase_preserves_exact_bytes_and_comments() -> Result<()> {
    let python = |base: &str, left: &str, right: &str| {
        let row = |expr: &str| format!("    return {expr}\n");
        syntax::rebase("price.py", &row(base), &row(left), &row(right)).map(|(s, _)| s)
    };
    assert_eq!(
        python("a - b", "min(max(a - b, floor), a)", "a - min(b, 500)")?,
        "    return min(max(a - min(b, 500), floor), a)\n"
    );
    assert_eq!(python("amount - coupon","max(amount - min(coupon, 500), min(floor, amount))","((amount * 90 // 100) if is_member else amount) - coupon")?,"    return max(((amount * 90 // 100) if is_member else amount) - min(coupon, 500), min(floor, amount))\n");
    assert_eq!(
        python(
            "x*1+0  # unchanged",
            "x*2+0  # unchanged",
            "x*1+3  # unchanged"
        )?,
        "    return x*2+3  # unchanged\n"
    );
    for (left, right) in [
        ("max(0, a - b)", "abs(a - b)"),
        ("a + b", "a * b"),
        ("max(a - b, a - b)", "a - min(b, 5)"),
        ("a - charge(b)", "a * 2 - b"),
        ("a - b[0]", "a * 2 - b"),
        ("a - min(b, 5)", "a - min(b, 3)"),
        ("a - min(b, 5)", "a*2-b"),
        ("min(max(a - b, floor), a - c)", "a - min(b, 5)"),
    ] {
        assert!(python("a - b", left, right).is_err(), "{left} {right}");
    }
    Ok(())
}
#[test]
fn unsafe_syntax_and_opaque_calls_are_rejected() {
    for path in [
        "script.ts",
        "Price.java",
        "Price.cs",
        "view.jsx",
        "price.tsx",
        "price.js",
    ] {
        assert!(syntax::merge(
            path,
            "return a - b;",
            "return debit(a) - b;",
            "return a - (b + 1);"
        )
        .is_err());
    }
    for (path, code) in [
        ("x.vue", "<script lang=\"ts\">let a: = 1</script>"),
        ("x.vue", "<template>{{ x + }}</template>"),
        ("Price.java", "class F { int f(){return 2 + ;}}"),
        ("view.tsx", "let x = <span>{a +}</span>"),
    ] {
        assert!(syntax::validate(path, code).is_err());
    }
    for (base, a, b) in [
        ("return user.price", "return admin.price", "return user.tax"),
        ("return a + b", "log(); return x + b", "return a + y"),
        (
            "const price = a + b",
            "const total = a + b",
            "const price = a + x",
        ),
    ] {
        assert!(syntax::merge("view.ts", base, a, b).is_err());
    }
    for outer in [
        "Math.ceil((a * b) / x) * x",
        "Math.ceil((a * b) / 4) * (a * b)",
        "f(a * b) * 4",
    ] {
        assert!(
            syntax::merge(
                "expr.ts",
                "return a * b",
                &format!("return {outer}"),
                "return a * (b + 1)"
            )
            .is_err(),
            "{outer}"
        );
    }
}
#[test]
fn nested_rounding_and_conditional_operand_keep_identity() -> Result<()> {
    let statement = |active: &[usize]| {
        let exponent = if active.contains(&0) {
            "Math.max(0, Math.floor((n - 1) / 2))"
        } else {
            "Math.max(0, n - 1)"
        };
        let mut value = format!("base * factor ** {exponent}");
        if active.contains(&1) {
            value = format!("Math.ceil(({value}) / 250) * 250");
        }
        let cap = if active.contains(&2) {
            "n >= 4 ? Math.max(1, Math.floor(limit * 0.6)) : limit"
        } else {
            "limit"
        };
        format!("return Math.min({cap}, {value})")
    };
    for order in ORDERS {
        let base = statement(&[]);
        let mut layer = compose::Layer::new("timeout.ts", body(&base))?;
        for (i, actor) in order.iter().enumerate() {
            let independent = statement(&[*actor]);
            let expected = statement(&order[..=i]);
            if i > 0 {
                assert_eq!(
                    syntax::rebase(
                        "timeout.ts",
                        &base,
                        compose::text(&layer.value).unwrap(),
                        &independent
                    )?
                    .0,
                    expected
                );
            }
            let id = actor.to_string();
            assert_eq!(
                layer
                    .extract(&mut author(&id), &body(&base), &body(&expected))?
                    .body,
                body(&independent)
            );
            layer.apply(&id, &body(&independent), None)?;
            assert_eq!(layer.value, body(&expected));
        }
    }
    Ok(())
}

#[test]
fn expert_third_party_wrapper_is_not_transferred_or_erased() -> Result<()> {
    let base = "return { delay: x * 2, attempt: n + 1 }";
    let wrapped = "return { delay: Math.max(1, Math.ceil(x * 2)), attempt: n + 1 }";
    let current = "return { delay: Math.max(1, Math.ceil(x * 4)), attempt: Math.max(0, n) + 1 }";
    let proposal = current.replace("* 4", "* 3");
    let rows = Map::from([
        ("wrap".into(), wrapped.to_owned()),
        ("factor".into(), base.replace("* 2", "* 4")),
        (
            "counter".into(),
            base.replace("n + 1", "Math.max(0, n) + 1"),
        ),
    ]);
    syntax::prove_rows("price.ts", base, &rows, current)?;
    let out = syntax::projections("price.ts", base, current, &rows, "counter", &proposal)?;
    assert_eq!(out["factor"], base);
    assert_eq!(out["wrap"], wrapped);
    assert_eq!(out["counter"], rows["counter"].replace("* 2", "* 3"));
    assert!(syntax::projections(
        "price.ts",
        base,
        current,
        &rows,
        "counter",
        "return opaque(x)"
    )
    .is_err());
    assert!(syntax::projections(
        "price.ts",
        base,
        current,
        &rows,
        "counter",
        "return { delay: x, attempt: n }"
    )
    .is_err());
    Ok(())
}
