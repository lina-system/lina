from __future__ import annotations

import subprocess
import sys
from pathlib import Path
from typing import NamedTuple

import pytest

REPO = Path(__file__).resolve().parents[2]
SCRIPT = REPO / "scripts" / "ci" / "check_anti_slop.py"
sys.path.insert(0, str(SCRIPT.parent))

import check_anti_slop as cas


class RuleFixture(NamedTuple):
    rel_path: str
    positives: list[str]
    negatives: list[str]


RULE_FIXTURES: dict[str, RuleFixture] = {
    "focused-test": RuleFixture(
        "apps/web/src/sample.test.ts",
        [
            'test.only("runs alone", () => {});\n',
            'it.only("runs alone", () => {});\n',
            'describe.only("focused suite", () => {});\n',
            'const url = "https://example.com"; test.only("after url", () => {});\n',
            'test.only.each([1, 2])("case %i", (n) => {});\n',
            'describe.only.each([[1], [2]])("suite %i", () => {});\n',
            'it.concurrent.only("in parallel", async () => {});\n',
            "const tick = /`/;\ntest.only(\"after a regex with a backtick\", () => {});\n",
            'const label = `${name}`;\ntest.only("after a template", () => {});\n',
        ],
        [
            'test("only runs once", () => {});\n',
            '// test.only("commented out", () => {});\n',
            'const msg = "do not commit it.only()";\n',
            '/* describe.only("in block comment", () => {}); */\n',
            'test.each([1, 2])("case %i only", (n) => {});\n',
            "expect(flags.test.only).toBe(true);\n",
            "const focused = /test\\.only\\(/;\n",
        ],
    ),
    "snapshot-test": RuleFixture(
        "apps/web/src/sample.test.tsx",
        [
            "expect(tree).toMatchSnapshot();\n",
            "expect(html).toMatchInlineSnapshot(`<div/>`);\n",
            "expect(() => parse(input)).toThrowErrorMatchingSnapshot();\n",
            'expect(() => parse(input)).toThrowErrorMatchingInlineSnapshot(`"bad input"`);\n',
            'await expect(html).toMatchFileSnapshot("./page.html");\n',
            "await expect(page).toMatchAriaSnapshot(`- button`);\n",
            "expect(toDomainSnapshot(model)).toMatchSnapshot();\n",
        ],
        [
            'expect(tree.textContent).toBe("ready");\n',
            "// expect(tree).toMatchSnapshot();\n",
            'const hint = "avoid toMatchInlineSnapshot()";\n',
            "expect(() => parse(input)).toThrowError(/bad input/);\n",
            "const state = store.takeSnapshot();\n",
            "expect(toDomainSnapshot(model)).toEqual({ id: 1 });\n",
        ],
    ),
    "rust-ignored-test": RuleFixture(
        "core/src/sample.rs",
        [
            "#[ignore]\n#[test]\nfn skipped() {}\n",
            '#[ ignore = "flaky" ]\n#[test]\nfn flaky() {}\n',
            "const QUOTE: char = '\"';\n#[ignore]\n#[test]\nfn after_char_quote() {}\n",
        ],
        [
            "#[test]\nfn runs() {}\n",
            "// #[ignore]\n#[test]\nfn runs_with_comment() {}\n",
            'const NOTE: &str = "#[ignore]";\n',
            'const RAW: &str = r#"#[ignore]"#;\n',
            'const BYTES: &[u8] = br#"#[ignore]"#;\n',
            "fn borrow<'a>(s: &'a str) -> &'a str { s }\n#[test]\nfn ok() {}\n",
        ],
    ),
    "rust-prod-stub": RuleFixture(
        "core/src/sample.rs",
        [
            "pub fn pending() {\n    todo!();\n}\n",
            'pub fn missing() -> i32 {\n    unimplemented!("wire later")\n}\n',
            "#[cfg(test)]\nmod tests {\n    #[test]\n    fn ok() { todo!(); }\n}\n\npub fn after_tests() {\n    todo!();\n}\n",
            "#[cfg(test)]\nmod tests {\n    #[test]\n    fn ok() { unimplemented!(); }\n}\n\npub fn also_after_tests() {\n    unimplemented!();\n}\n",
        ],
        [
            "// todo!() and unimplemented!() in comments\n",
            'const NOTE: &str = "todo!() and unimplemented!()";\n',
            'const RAW: &str = r#"unimplemented!("ok")"#;\n',
            "#[cfg(test)]\nmod tests {\n    #[test]\n    fn stub_in_mod() { todo!(); }\n}\n",
            "#[cfg(test)]\nfn test_helper() { unimplemented!(); }\n",
            "#[test]\nfn bare_test() { todo!(); }\n",
            "#[tokio::test(start_paused = true)]\nasync fn async_test() { unimplemented!(); }\n",
            "#[cfg(test)]\nfn constrained<T, U>() where T: Send, U: Sync { todo!(); }\n",
            "#![cfg(test)]\nfn whole_file_test_only() { todo!(); unimplemented!(); }\n",
            "pub fn my_todo() {}\n",
        ],
    ),
    "sleep-in-test": RuleFixture(
        "agent-runtime/lina/test/sample.test.ts",
        [
            "await new Promise((r) => setTimeout(r, 150));\n",
            "await new Promise(resolve => setTimeout(resolve, 50));\n",
            "await Bun.sleep(500);\n",
        ],
        [
            "await waitFor(() => expect(ready).toBe(true));\n",
            "vi.advanceTimersByTime(500);\n",
            "// await Bun.sleep(100);\n",
            'const msg = "avoid Bun.sleep(10) and new Promise(r => setTimeout(r, 10))";\n',
        ],
    ),
    "unannotated-skip": RuleFixture(
        "apps/web/tests/sample.test.ts",
        [
            'test.skip("later", () => {});\n',
            'it.skip("x", () => {}); // skipped\n',
            'describe.skip("https://example.com/#123", () => {});\n',
            'test.skip.each([1, 2])("case %i", (n) => {});\n',
        ],
        [
            '// reason: webkit lacks API\ntest.skip("x", () => {});\n',
            '// TODO: re-enable after migration\nit.skip("x", () => {});\n',
            'describe.skip("x", () => {}); // #680\n',
            'test("skip button works", () => {});\n',
            'test.skipIf(process.platform === "win32")("posix paths", () => {});\n',
        ],
    ),
    "broad-module-mock": RuleFixture(
        "apps/web/src/sample.test.ts",
        [
            'vi.mock("./api", () => ({}));\n',
            'jest.mock("fs");\n',
            'mock.module("./db", () => ({}));\n',
        ],
        [
            "const source = new FakeSource();\n",
            'vi.spyOn(source, "fetch");\n',
            '// vi.mock("./api");\n',
            'const doc = "replace vi.mock() with fakes";\n',
        ],
    ),
    "empty-catch": RuleFixture(
        "apps/web/src/sample.ts",
        [
            "try { work(); } catch {}\n",
            "try { work(); } catch (err) { }\n",
            "try {\n  work();\n} catch (err) {\n}\n",
        ],
        [
            "try { work(); } catch (err) { log(err); }\n",
            "try { work(); } catch { /* intentional */ }\n",
            "try {\n  work();\n} catch (err) {\n  // expected when file is absent\n}\n",
            'const text = "try {} catch {}";\n',
        ],
    ),
    "unsafe-any-cast": RuleFixture(
        "agent-runtime/lina/sample.ts",
        [
            "const x = value as any;\n",
            "return (node as any).id;\n",
            "const tick = /`/;\nconst x = value as any;\n",
            "const fence = /^```/;\nconst y = value as any;\n",
            "const id = `${(node as any).id}`;\n",
            "const a = 4 / 2;\nconst b = value as any; // after a division, not a regex\n",
        ],
        [
            "const x = value as unknown as Target;\n",
            "// never cast as any\n",
            'const note = "treat as any other string";\n',
            "const hasAny = true;\n",
            "const re = /as any/;\n",
            "const text = `cast as any`;\n",
        ],
    ),
}

_RULES_BY_ID = {rule.id: rule for rule in cas.RULES}


def _write_files(root: Path, files: dict[str, str]) -> None:
    for rel, text in files.items():
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")


def _run_cli(root: Path, *extra: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(SCRIPT), "--root", str(root), *extra],
        capture_output=True,
        text=True,
        encoding="utf-8",
        timeout=60,
        check=False,
    )


def test_every_rule_has_positive_and_negative_fixtures():
    assert set(RULE_FIXTURES) == {rule.id for rule in cas.RULES}
    for rule_id, fixture in RULE_FIXTURES.items():
        assert fixture.positives, f"{rule_id} must have at least one positive fixture"
        assert fixture.negatives, f"{rule_id} must have at least one negative fixture"


@pytest.mark.parametrize("file", ["crates/lina-talk/src/lib.rs", "apps/lina-telegram/src/main.rs"])
def test_new_workspace_checks_production_and_tests(tmp_path: Path, file: str):
    _write_files(tmp_path, {file: "fn run() { todo!() }\n#[ignore]\n#[test]\nfn skipped() {}\n"})
    result = _run_cli(tmp_path)
    assert result.returncode == 1
    assert "[rust-prod-stub]" in result.stdout and "[rust-ignored-test]" in result.stdout


@pytest.mark.parametrize(
    ("rule_id", "rel_path", "snippet"),
    [
        (rule_id, fixture.rel_path, snippet)
        for rule_id, fixture in RULE_FIXTURES.items()
        for snippet in fixture.positives
    ],
)
def test_rule_catches_positive_fixture(tmp_path: Path, rule_id: str, rel_path: str, snippet: str):
    _write_files(tmp_path, {rel_path: snippet})
    _, findings = cas.check(tmp_path)
    matched = [f for f in findings if f.rule_id == rule_id]
    assert matched, f"expected {rule_id} to catch {snippet!r} in {rel_path}"
    assert matched[0].severity == _RULES_BY_ID[rule_id].severity
    assert matched[0].path == rel_path


@pytest.mark.parametrize(
    ("rule_id", "rel_path", "snippet"),
    [
        (rule_id, fixture.rel_path, snippet)
        for rule_id, fixture in RULE_FIXTURES.items()
        for snippet in fixture.negatives
    ],
)
def test_rule_allows_negative_fixture(tmp_path: Path, rule_id: str, rel_path: str, snippet: str):
    _write_files(tmp_path, {rel_path: snippet})
    _, findings = cas.check(tmp_path)
    matched = [f for f in findings if f.rule_id == rule_id]
    assert not matched, f"expected {rule_id} to allow {snippet!r}, got {matched}"


def test_generated_and_vendored_paths_are_excluded(tmp_path: Path):
    _write_files(
        tmp_path,
        {
            "apps/client/src/api/schema.generated.ts": "export const x = (1 as any); try {} catch {}\n",
            "apps/web/src/kit/vendor.ts": "export const y = (2 as any); try {} catch {}\n",
            "apps/web/tests/e2e.spec.ts": 'test.skip(true, "playwright conditional skip");\n',
        },
    )
    scanned, findings = cas.check(tmp_path)
    assert scanned == 0
    assert findings == []


def test_cli_exits_one_on_error_and_emits_gha_annotation(tmp_path: Path):
    _write_files(tmp_path, {"apps/web/src/bad.test.ts": 'const ok = 1;\ntest.only("bad", () => {});\n'})
    proc = _run_cli(tmp_path)
    assert proc.returncode == 1, proc.stdout + proc.stderr
    assert "::error file=apps/web/src/bad.test.ts,line=2::[focused-test]" in proc.stdout
    assert "1 error(s), 0 warning(s)" in proc.stdout


def test_cli_warns_without_failing_unless_strict(tmp_path: Path):
    _write_files(tmp_path, {"apps/web/src/prod.ts": "export const x = (1 as any);\n"})

    normal = _run_cli(tmp_path)
    assert normal.returncode == 0, normal.stdout + normal.stderr
    assert "::warning file=apps/web/src/prod.ts,line=1::[unsafe-any-cast]" in normal.stdout
    assert "0 error(s), 1 warning(s)" in normal.stdout

    strict = _run_cli(tmp_path, "--strict")
    assert strict.returncode == 1, strict.stdout + strict.stderr
    assert "::warning file=apps/web/src/prod.ts,line=1::[unsafe-any-cast]" in strict.stdout


def test_regex_with_backtick_in_real_product_file_does_not_hide_later_code(tmp_path: Path):
    source = REPO / "apps" / "web" / "src" / "markdown.tsx"
    text = source.read_text(encoding="utf-8")
    assert "`" in text
    probe = "export const probe = (1 as any);\n"
    _write_files(tmp_path, {"apps/web/src/markdown.tsx": text.rstrip("\n") + "\n" + probe})
    _, findings = cas.check(tmp_path)
    probe_line = text.rstrip("\n").count("\n") + 2
    assert ("unsafe-any-cast", probe_line) in {(f.rule_id, f.line) for f in findings}


_JSX_TEXT_TEST = """\
import { render } from "./render";

test("renders the hint", () => {
  render(
    <>
      <span>Use test.only() here</span>
      <p title="it.only() in an attribute">Don't call describe.only(...) or expect(x).toMatchSnapshot()</p>
      <Row key={1} {...props}>
        {items.map((item) => <i key={item}>it.only({item})</i>)}
      </Row>
    </>,
  );
});
"""


def test_jsx_text_in_a_tsx_test_is_not_scanned_as_code(tmp_path: Path):
    _write_files(tmp_path, {"apps/web/src/hint.test.tsx": _JSX_TEXT_TEST})
    _, findings = cas.check(tmp_path)
    assert findings == []


def test_focused_calls_next_to_jsx_text_are_still_errors(tmp_path: Path):
    source = """\
test.only("before the markup", () => {});
const hint = <span>Use test.only() here</span>;
it.only("after the markup", () => {
  render(<button onClick={() => describe.only("in an attribute", () => {})}>it.only() text</button>);
});
const generic = <T,>(value: T) => value;
describe.only("after a generic arrow", () => {});
const label = <b>{`${name}`} test.only() text</b>;
test.only("after a template in markup", () => {});
"""
    _write_files(tmp_path, {"apps/web/src/focus.test.tsx": source})
    _, findings = cas.check(tmp_path)
    assert [(f.rule_id, f.line) for f in findings] == [("focused-test", n) for n in (1, 3, 4, 7, 9)]


def test_cli_exits_one_on_rust_prod_stub_after_inline_test_mod(tmp_path: Path):
    source = (
        "#[cfg(test)]\n"
        "mod tests {\n"
        "    #[test]\n"
        "    fn ok() { todo!(); }\n"
        "}\n"
        "\n"
        "pub fn prod() {\n"
        "    unimplemented!();\n"
        "}\n"
    )
    _write_files(
        tmp_path,
        {
            "core/src/sample.rs": source,
            "core/src/tests.rs": "fn test_only() { todo!(); }\n",
            "core/tests/integration.rs": "fn int_only() { unimplemented!(); }\n",
        },
    )
    proc = _run_cli(tmp_path)
    assert proc.returncode == 1, proc.stdout + proc.stderr
    assert "::error file=core/src/sample.rs,line=8::[rust-prod-stub]" in proc.stdout
    assert "1 error(s), 0 warning(s)" in proc.stdout


def test_cli_scopes_inner_cfg_test_to_enclosing_module(tmp_path: Path):
    source = (
        "pub fn prod() {\n"
        "    unimplemented!();\n"
        "}\n"
        "\n"
        "mod checks {\n"
        "    #![cfg(test)]\n"
        "    #[test]\n"
        "    fn ok() {\n"
        "        todo!();\n"
        "    }\n"
        "}\n"
        "\n"
        "pub fn after() {\n"
        "    todo!();\n"
        "}\n"
    )
    _write_files(
        tmp_path,
        {
            "core/src/scoped.rs": source,
            "core/src/file_test_only.rs": "#![cfg(test)]\nfn skipped() { todo!(); }\n",
        },
    )
    proc = _run_cli(tmp_path)
    assert proc.returncode == 1, proc.stdout + proc.stderr
    assert "::error file=core/src/scoped.rs,line=2::[rust-prod-stub]" in proc.stdout
    assert "::error file=core/src/scoped.rs,line=14::[rust-prod-stub]" in proc.stdout
    assert "line=9" not in proc.stdout
    assert "file_test_only.rs" not in proc.stdout
    assert "2 error(s), 0 warning(s)" in proc.stdout


def test_cli_bounds_cfg_test_on_variants_fields_and_match_arms(tmp_path: Path):
    outbound_like = (
        "enum Resolver {\n"
        "    System,\n"
        "    #[cfg(test)]\n"
        "    Static(Vec<IpAddr>),\n"
        "}\n"
        "\n"
        "pub fn strip_ipv6_brackets() {\n"
        "    unimplemented!();\n"
        "}\n"
    )
    struct_and_match = (
        "struct S {\n"
        "    #[cfg(test)]\n"
        "    pub f: HashMap<String, i32>,\n"
        "    real: i32,\n"
        "}\n"
        "\n"
        "pub fn eval(x: i32) -> i32 {\n"
        "    match x {\n"
        "        #[cfg(test)]\n"
        "        0 => todo!(),\n"
        "        _ => unimplemented!(),\n"
        "    }\n"
        "}\n"
    )
    _write_files(
        tmp_path,
        {
            "core/src/outbound.rs": outbound_like,
            "core/src/arms.rs": struct_and_match,
        },
    )
    proc = _run_cli(tmp_path)
    assert proc.returncode == 1, proc.stdout + proc.stderr
    assert "::error file=core/src/outbound.rs,line=8::[rust-prod-stub]" in proc.stdout
    assert "::error file=core/src/arms.rs,line=11::[rust-prod-stub]" in proc.stdout
    assert "line=10" not in proc.stdout
    assert "2 error(s), 0 warning(s)" in proc.stdout


def test_cli_passes_on_real_repo_checkout():
    proc = _run_cli(REPO)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert "0 error(s)" in proc.stdout
