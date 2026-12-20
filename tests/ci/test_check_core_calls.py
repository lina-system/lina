"""scripts/ci/check_core_calls.py on small temporary trees: a planted tool or reply loop fails it, one-shot calls pass."""

from __future__ import annotations

import subprocess
import sys
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[2] / "scripts" / "ci" / "check_core_calls.py"
SRC = "core/src"
GATE = """
pub async fn complete(&self, request: Request<'_>) -> Result<Completion, ModelError> {
    let body = json!({
        "model": request.model,
        "messages": [
            {"role": "system", "content": request.system},
            {"role": "user", "content": request.input},
        ],
    });
    self.send(body).await
}
"""
REFINER = """
impl Refiner for Summary {
    // A loop { model.complete(..) } in a comment is no call.
    async fn refine(&self, model: &Magpie, agent: &AgentId, batch: &Batch) -> Option<String> {
        let note = "for each turn, model.complete( is named in a string";
        for turn in &batch.turns {
            check(turn, note);
        }
        refine::ask(model, Purpose::Summary { agent }, &batch.name, "low", "c", SYSTEM, &batch.input).await.ok()
    }
}
"""


def tree(tmp_path: Path, files: dict[str, str]) -> Path:
    for rel, text in {f"{SRC}/lib.rs": "pub mod model;\n", f"{SRC}/platform/models/model/magpie.rs": GATE, **files}.items():
        (tmp_path / rel).parent.mkdir(parents=True, exist_ok=True)
        (tmp_path / rel).write_text(text, encoding="utf-8")
    return tmp_path


def run(root: Path) -> tuple[int, str]:
    proc = subprocess.run([sys.executable, str(SCRIPT), "--root", str(root)],
                          capture_output=True, text=True, timeout=60, check=False)
    return proc.returncode, proc.stdout + proc.stderr


def test_one_shot_calls_pass(tmp_path: Path) -> None:
    root = tree(tmp_path, {f"{SRC}/memory/refine/summary.rs": REFINER})
    assert run(root) == (0, "")


def test_a_planted_tool_fails(tmp_path: Path) -> None:
    planted = GATE.replace('"model": request.model,', '"model": request.model,\n        "tools": request.tools,')
    code, out = run(tree(tmp_path, {f"{SRC}/platform/models/model/magpie.rs": planted}))
    assert code == 1
    assert f'{SRC}/platform/models/model/magpie.rs:5: tools: "tools": request.tools,' in out


def test_an_earlier_answer_sent_back_fails(tmp_path: Path) -> None:
    planted = GATE.replace(
        '{"role": "user", "content": request.input},',
        '{"role": "user", "content": request.input},\n            {"role": "assistant", "content": request.answer},',
    )
    code, out = run(tree(tmp_path, {f"{SRC}/platform/models/model/magpie.rs": planted}))
    assert code == 1 and f"{SRC}/platform/models/model/magpie.rs:8: tools:" in out


def test_a_planted_loop_that_sends_the_reply_back_fails(tmp_path: Path) -> None:
    planted = """
async fn think(services: &Services, agent: &AgentId, first: String) -> String {
    let mut said = first;
    loop {
        let request = Request { purpose: Purpose::Sentence { agent }, input: &said, ..base() };
        said = services.model.complete(request).await.unwrap().text;
        if said.ends_with("done") {
            return said;
        }
    }
}
"""
    code, out = run(tree(tmp_path, {f"{SRC}/goals/drive.rs": planted}))
    assert code == 1
    assert f"{SRC}/goals/drive.rs:6: loop: fn think: said = services.model.complete(request)" in out


def test_a_reply_loop_fails_for_any_receiver(tmp_path: Path) -> None:
    judge = """
async fn judge(gateway: &Magpie, mut text: String) {
    while !text.is_empty() {
        let request = Request { input: &text, ..base() };
        text = timeout_at(deadline, CALL).await.unwrap().unwrap().text;
    }
}
"""
    for call in ("gateway.complete(request)", "Magpie::complete(gateway, request)",
                 "provider.complete(Request { input: &text, ..base() },)"):
        code, out = run(tree(tmp_path, {f"{SRC}/judge.rs": judge.replace("CALL", call)}))
        assert code == 1 and "loop: fn judge:" in out, call


def test_while_rejects_feedback_in_the_condition_and_in_the_body(tmp_path: Path) -> None:
    condition = """
async fn think(model: &Magpie, mut text: String) {
    while let Ok(answer) = model.complete(Request { input: &text, ..base() }).await {
        text = answer.text;
    }
}
"""
    body = """
async fn think(model: &Magpie, mut text: String) {
    while ready(Options { active: true }) {
        text = model.complete(Request { input: &text, ..base() }).await.unwrap().text;
    }
}
"""
    for source in (condition, body):
        code, out = run(tree(tmp_path, {f"{SRC}/judge.rs": source}))
        assert code == 1 and "loop: fn think:" in out, source


def test_destructuring_keeps_the_condition_and_body_in_scope(tmp_path: Path) -> None:
    condition = """
async fn check(model: &Magpie, mut input: String) {
    while let Step::More { next, .. } = decode(model.complete(request(&input)).await) {
        input = next;
    }
}
"""
    body = """
async fn check(model: &Magpie, mut input: String) {
    while let Step::More { next, .. } = step(&input) {
        input = model.complete(request(&next)).await.unwrap().text;
    }
}
"""
    iteration = """
async fn check(model: &Magpie, mut input: String) {
    for Item { key, .. } in items(model.complete(seed()).await) {
        input = model.complete(request(&input, key)).await.unwrap().text;
    }
}
"""
    for name, source, line in (("condition", condition, 3), ("body", body, 4), ("for", iteration, 4)):
        code, out = run(tree(tmp_path / name, {f"{SRC}/judge.rs": source}))
        assert code == 1 and f"{SRC}/judge.rs:{line}: loop: fn check:" in out, name
        assert out.count("loop: fn check:") == 1, name


def test_a_block_condition_includes_nested_calls_and_stops_at_the_body_end(tmp_path: Path) -> None:
    source = """
async fn check(model: &Magpie, mut input: String) {
    while {
        ready(model.complete(request(&input)).await)
    } && enabled(Options { limits: [limit(model.complete(request(&input)).await)] }) {
        input = model.complete(request(&input)).await.unwrap().text;
    }
    model.complete(final_request()).await;
}
"""
    code, out = run(tree(tmp_path, {f"{SRC}/judge.rs": source}))
    assert code == 1
    for line in (4, 5, 6):
        assert f"{SRC}/judge.rs:{line}: loop: fn check:" in out
    assert out.count("loop: fn check:") == 3


def test_generic_iterator_types_end_before_the_repeated_body(tmp_path: Path) -> None:
    source = """
async fn check(model: &Magpie, mut input: String) {
    for _ in stream(model.complete(seed()).await) as Box<dyn Iterator<Item = Vec<u8>>> {
        input = model.complete(request(&input)).await.unwrap().text;
    }
    { model.complete(final_request()).await; }
}
"""
    code, out = run(tree(tmp_path, {f"{SRC}/judge.rs": source}))
    assert code == 1 and f"{SRC}/judge.rs:4: loop: fn check:" in out
    assert out.count("loop: fn check:") == 1


def test_comparisons_can_take_a_block_operand_before_the_loop_body(tmp_path: Path) -> None:
    source = """
async fn check(model: &Magpie, mut input: String) {
    while low < high && count > { minimum() } {
        input = model.complete(request(&input)).await.unwrap().text;
    }
    model.complete(final_request()).await;
}
"""
    code, out = run(tree(tmp_path, {f"{SRC}/judge.rs": source}))
    assert code == 1 and f"{SRC}/judge.rs:4: loop: fn check:" in out
    assert out.count("loop: fn check:") == 1


def test_a_cast_ends_before_the_next_operand(tmp_path: Path) -> None:
    for condition in ("size > min as usize && count < max", "bits as u32 & mask < limit",
                      "scale as usize * count < max"):
        source = f"""
async fn check(model: &Magpie, mut input: String) {{
    while {condition} {{
        input = model.complete(request(&input)).await.unwrap().text;
    }}
}}
"""
        code, out = run(tree(tmp_path, {f"{SRC}/judge.rs": source}))
        assert code == 1 and "loop: fn check:" in out, condition


def test_a_review_retry_cannot_feed_back_the_answer(tmp_path: Path) -> None:
    review = """
async fn review(model: &Magpie, mut text: String) {
    for _ in 0..2 {
        let request = Request { input: &text, ..base() };
        text = model.complete(request).await.unwrap().text;
    }
}
"""
    code, out = run(tree(tmp_path, {f"{SRC}/application/evaluation/grade.rs": review}))
    assert code == 1 and "loop: fn review:" in out


def test_a_refiner_call_in_a_for_loop_or_an_iterator_fails(tmp_path: Path) -> None:
    looped = """
async fn chain(model: &Magpie, agent: &AgentId, parts: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for part in parts {
        out.push(refine::ask(model, Purpose::Summary { agent }, "m", "low", "c", "s", part).await.unwrap());
    }
    out
}

fn each(model: &Magpie, parts: &[String]) -> Vec<impl Future> {
    parts.iter().map(|part| ask_night(model, part)).collect()
}
"""
    code, out = run(tree(tmp_path, {f"{SRC}/memory/refine/chain.rs": looped}))
    assert code == 1
    assert f"{SRC}/memory/refine/chain.rs:5: loop: fn chain:" in out
    assert f"{SRC}/memory/refine/chain.rs:11: loop: fn each:" in out


def test_an_allowed_retry_passes_only_in_its_own_function(tmp_path: Path) -> None:
    retry = """
async fn ask(&self, request: Request<'_>) -> Result<Value, String> {
    for _ in 0..2 {
        let reply = self.model.complete(request).await.map_err(|e| e.into_message())?.text;
        if let Ok(parsed) = serde_json::from_str(&reply) {
            return Ok(parsed);
        }
    }
    Err(String::new())
}
"""
    assert run(tree(tmp_path, {f"{SRC}/application/evaluation/voice.rs": retry}))[0] == 0
    assert run(tree(tmp_path, {f"{SRC}/application/evaluation/grade.rs": retry.replace("fn ask", "fn review")})) == (0, "")
    code, out = run(tree(tmp_path, {f"{SRC}/application/evaluation/voice.rs": retry.replace("fn ask", "fn ask_more")}))
    assert code == 1 and f"{SRC}/application/evaluation/voice.rs:4: loop: fn ask_more:" in out


def test_a_chat_endpoint_outside_the_gate_fails(tmp_path: Path) -> None:
    other = 'const URL: &str = "http://127.0.0.1:3425/v1/chat/completions";\n// chat/completions in a comment\n'
    code, out = run(tree(tmp_path, {f"{SRC}/talk/notice.rs": other}))
    assert code == 1
    assert f"{SRC}/talk/notice.rs:1: endpoint:" in out and "notice.rs:2" not in out
