from itertools import permutations

import pytest

from app.workspace_host.joint import compose, languages, rebase

CASES = [
    ("row.tsx", "function Row(){\n%s\nreturn label\n}", "const label = <span>{%s}</span>"),
    ("math.ts", "%s", "const delta = (amount: number, tax: number) => %s"),
    ("Quote.java", "class Quote { int f(int amount,int tax){\n%s\nreturn value;\n}}", "int value = %s;"),
    ("Pricing.java", "class Pricing { int f(int amount, int tax){\n%s\n}}", "return %s;"),
    ("pricing.ts", "const f = (amount:number,tax:number) => {\n%s\n}", "return %s"),
    ("pricing.js", "function f(amount,tax){\n%s\n}", "return %s"),
    ("price.tsx", "function F(){\n%s\n}", "return <span>{%s}</span>"),
    ("price.jsx", "function F(){\n%s\n}", "return <span>{%s}</span>"),
    ("Price.vue", '<script lang="ts" setup>\nfunction f(){\n%s\n}\n</script>', "return %s"),
    ("Price.vue", "<template>\n%s\n</template>", "<div>{{ %s }}</div>"),
    ("price.go", "package p\nfunc f(amount,tax int) int {\n%s\n}", "return %s"),
    ("Price.kt", "fun f(amount:Int,tax:Int): Int {\n%s\n}", "return %s"),
    ("Price.cs", "class Pricing { int F(int amount,int tax){\n%s\n}}", "return %s;"),
    ("Price.php", "<?php function f($amount,$tax) {\n%s\n}", "return %s;"),
]


@pytest.mark.parametrize(("key", "container", "stmt"), CASES)
def test_independent_projections_in_all_orders(key, container, stmt):
    def source(expr):
        if key.endswith(".php"):
            expr = expr.replace("amount", "$amount").replace("tax", "$tax")
        return (container % (stmt % expr)).encode(), False

    base = source("amount - tax + 1")
    changes = [source("(amount * 2) - tax + 1"), source("amount - (tax / 2) + 1"), source("amount - tax + 3")]
    joint = source("(amount * 2) - (tax / 2) + 3")
    languages.validate(key, joint[0])
    for a, b, c in permutations(changes):
        layer = compose.File(key, base)
        positions = [str(i + 1) for i in range(len(base[0].splitlines()))]
        layer.apply("A", a, positions)
        layer.apply("B", b, positions)
        assert rebase.combine(key, base, layer.value, c) == joint
        assert layer.extract("C", base, None, joint)[0] == c
        layer.apply("C", c, positions)
        assert layer.value == joint
    with pytest.raises(compose.Conflict):
        rebase.combine(key, base, source("amount * tax + 1"), source("amount / tax + 1"))


@pytest.mark.parametrize("key", ["script.ts", "Price.java", "Price.cs", "view.jsx", "price.tsx", "price.js"])
def test_opaque_call_is_not_a_pure_wrapper(key):
    with pytest.raises(compose.Conflict):
        languages.merge(key, b"return a - b;", b"return debit(a) - b;", b"return a - (b + 1);")


@pytest.mark.parametrize(
    ("key", "data"),
    [
        ("x.vue", b'<script lang="ts">let a: = 1</script>'),
        ("x.vue", b"<template>{{ x + }}</template>"),
        ("Price.java", b"class F { int f(){return 2 + ;}}"),
        ("view.tsx", b"let x = <span>{a +}</span>"),
    ],
)
def test_invalid_syntax(key, data):
    with pytest.raises(SyntaxError):
        languages.validate(key, data)


def test_field_identity_and_multiple_statements_are_not_composable():
    for base, a, b in [
        (b"return user.price", b"return admin.price", b"return user.tax"),
        (b"return a + b", b"log(); return x + b", b"return a + y"),
        (b"const price = a + b", b"const total = a + b", b"const price = a + x"),
    ]:
        with pytest.raises(compose.Conflict):
            languages.merge("view.ts", base, a, b)


def test_nested_rounding_and_exponent_preserve_each_owner():
    def statement(active):
        exponent = "Math.max(0, Math.floor((n - 1) / 2))" if "a" in active else "Math.max(0, n - 1)"
        value = f"base * factor ** {exponent}"
        if "b" in active:
            value = f"Math.ceil(({value}) / 250) * 250"
        cap = "n >= 4 ? Math.max(1, Math.floor(limit * 0.6)) : limit" if "c" in active else "limit"
        return f"return Math.min({cap}, {value})".encode(), False

    key = "timeout.ts"
    base = statement("")
    for order in permutations("abc"):
        layer = compose.File(key, base)
        for index, author in enumerate(order):
            independent = statement(author)
            expected = statement(order[: index + 1])
            if index:
                assert rebase.combine(key, base, layer.value, independent) == expected
            assert layer.extract(author, base, None, expected)[0] == independent
            layer.apply(author, independent, ["1"])
            assert layer.value == expected


@pytest.mark.parametrize("outer", ["Math.ceil((a * b) / x) * x", "Math.ceil((a * b) / 4) * (a * b)", "f(a * b) * 4"])
def test_ambiguous_scaling_is_not_a_wrapper(outer):
    with pytest.raises(compose.Conflict):
        languages.merge("expr.ts", b"return a * b", f"return {outer}".encode(), b"return a * (b + 1)")
