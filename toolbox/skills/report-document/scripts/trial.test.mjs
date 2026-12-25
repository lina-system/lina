import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import * as fs from "node:fs";
import * as http from "node:http";
import * as os from "node:os";
import * as path from "node:path";
import { after, test } from "node:test";

const SCRIPT = new URL("./trial.mjs", import.meta.url).pathname;
const SOURCE = "배포는 금요일까지 마칠 예정이다.";
const BOX = "```lina:callout note 결론\n금요일까지 배포 예정\n```\n";

const made = [];
after(() => made.forEach((dir) => fs.rmSync(dir, { recursive: true, force: true })));

const says = (content) => ({ role: "assistant", content });
const calls = (name, args) => ({
  role: "assistant",
  content: null,
  tool_calls: [{ id: `call_${name}`, type: "function", function: { name, arguments: JSON.stringify(args) } }],
});
const report = (body) => calls("report", { title: "배포", summary: "배포 예정", line: "읽어 주세요.", body });
const names = (request) => (request.tools ?? []).map((tool) => tool.function.name);
const results = (request) => request.messages.filter((m) => m.role === "tool").map((m) => JSON.parse(m.content));

/** A gateway that answers each request with `reply(request)`, and what the script made of it. */
async function run(reply, flags = []) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "report-trial-"));
  made.push(root);
  fs.mkdirSync(path.join(root, "sources"));
  fs.writeFileSync(path.join(root, "sources/deploy.md"), SOURCE);
  const requests = [];
  const server = http.createServer(async (req, res) => {
    let text = "";
    for await (const chunk of req) text += chunk;
    const request = JSON.parse(text);
    requests.push({ url: req.url, authorization: req.headers.authorization, ...request });
    const message = reply(request);
    res.writeHead(message ? 200 : 500, { "content-type": "application/json" });
    res.end(JSON.stringify(message ? { choices: [{ message }] } : { error: "down" }));
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const out = path.join(root, "out");
  const args = ["--gateway", `http://127.0.0.1:${server.address().port}/v1`, "--writer", "w", "--checker", "c", "--sources", path.join(root, "sources"), "--out", out];
  const child = spawn(process.execPath, [SCRIPT, ...args, ...flags], { env: { ...process.env, TRIAL_KEY: "k-1" } });
  let stderr = "";
  child.stderr.on("data", (chunk) => (stderr += chunk));
  child.stdout.resume();
  const status = await new Promise((resolve) => child.on("close", resolve));
  server.close();
  const summary = fs.existsSync(path.join(out, "summary.json")) ? JSON.parse(fs.readFileSync(path.join(out, "summary.json"), "utf8")).summary : null;
  return { status, stderr, requests, summary };
}

test("only the guided variant is offered the guide, and the checker is not told which report it reads", async () => {
  const { status, stderr, requests, summary } = await run((request) => {
    if (request.model === "c") {
      const invented = request.messages[1].content.includes("승인 필요") ? ["승인"] : [];
      return says(`\`\`\`json\n${JSON.stringify({ meaning_changes: [], invented })}\n\`\`\``);
    }
    if (!names(request).includes("report_guide")) return report("승인 필요. 배포를 마친다.");
    return results(request).length ? report(BOX) : calls("report_guide", {});
  }, ["--runs", "2", "--key-env", "TRIAL_KEY"]);
  assert.equal(status, 0, stderr);
  assert.ok(requests.every((r) => r.url === "/v1/chat/completions" && r.authorization === "Bearer k-1"));

  const guide = requests.flatMap(results).find((r) => r.guide).guide;
  assert.ok(guide.startsWith("# Writing a report document in Korean\n") && guide.includes("\n# Korean Protocol\n"));
  const judged = requests.filter((r) => r.model === "c");
  assert.equal(judged.length, 4);
  for (const request of judged) {
    assert.ok(request.messages[1].content.includes(SOURCE));
    assert.doesNotMatch(JSON.stringify(request), /report_guide|current|\bkp\b/i);
  }
  const { current, kp } = summary;
  assert.deepEqual([current.count, current.invented, current.read_guide, current.rule_problems], [2, 2, 0, 2]);
  assert.deepEqual([kp.count, kp.invented, kp.read_guide, kp.rule_problems], [0, 0, 2, 0]);
});

test("a report over the limit goes back to the writer as the tool sends it back", async () => {
  const { status, stderr, summary } = await run((request) => {
    if (request.model === "c") return says('{"meaning_changes": [], "invented": []}');
    return results(request).some((r) => /over 8000/.test(r.error)) ? report(BOX) : report("가".repeat(8001));
  });
  assert.equal(status, 0, stderr);
  assert.equal(summary.current.visible_mean, summary.kp.visible_mean);
  assert.ok(summary.current.visible_mean < 100);
});

test("a missing report or verdict fails the trial and is never counted as no change", async () => {
  const noVerdict = await run((request) => (request.model === "c" ? says("I cannot tell.") : report(BOX)));
  assert.equal(noVerdict.status, 1);
  assert.deepEqual(noVerdict.summary, { current: { reports: 0, failed: 1 }, kp: { reports: 0, failed: 1 } });
  assert.equal((await run(() => null)).status, 1);
});

test("the writer never checks its own reports", async () => {
  const { status, requests } = await run(() => says(""), ["--checker", "w"]);
  assert.equal(status, 2);
  assert.equal(requests.length, 0);
});
