// The host's task agent against a scripted engine: what it opens the session with, what it allows, and what it
// reports back to the task suite.
import assert from "node:assert/strict";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import { test } from "node:test";
import { type AgentConfig, type RunHost, runTask } from "../src/agent.ts";
import type { Observation, Start } from "../src/protocol.ts";

const FAKE = path.join(import.meta.dirname, "fake-engine.ts");

async function setup(answer = "K-42", outcome = "completed") {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "browser-agent-"));
  const log = path.join(root, "frames.jsonl");
  const config: AgentConfig = {
    engine: [process.execPath, FAKE, log, answer, outcome],
    engineHome: path.join(root, "engine"),
    model: { id: "m", baseUrl: "http://127.0.0.1:9/v1", apiKey: "invented-key", contextWindow: 32_000, maxOutput: 4_096, images: true },
    roundLimit: 7,
  };
  const events: string[] = [];
  const observations: Observation[] = [{ kind: "snapshot", text: "tab t1 http://a/\n- heading \"Welcome\" [ref=e1]" }];
  const host: RunHost = {
    url: "http://127.0.0.1:7300",
    create: async (id) => void events.push(`create ${id}`),
    end: async (id) => (events.push(`end ${id}`), { steps: 1, observations }),
  };
  const start: Start = { url: "http://127.0.0.1:1/", origins: { a: "http://127.0.0.1:1", b: "http://localhost:2" }, control: "http://127.0.0.1:3", runDir: root };
  const frames = async () => (await fs.readFile(log, "utf8")).trim().split("\n").map((l) => JSON.parse(l) as Record<string, unknown>);
  return { config, host, start, events, observations, frames, root };
}

test("a task opens a session on the run's browser, allows only the browser tool, and reports the answer and tokens", async () => {
  const { config, host, start, events, observations, frames } = await setup("K-42", "completed");
  const run = await runTask(config, host, { id: "structure/long-text", group: "structure", prompt: "Report the code.", start }, new AbortController().signal);

  assert.deepEqual(run, { answer: "K-42", steps: 1, modelTokens: { input: 173, output: 12 }, observations });
  assert.deepEqual(events, ["create structure/long-text", "end structure/long-text"]);
  const got = await frames();
  const open = got.find((f) => f.type === "open")!;
  assert.deepEqual(open.browser, { url: "http://127.0.0.1:7300", run: "structure/long-text" });
  assert.deepEqual(open.tools, []);
  assert.equal(open.round_limit, 7);
  assert.deepEqual(got.find((f) => f.type === "say"), { type: "say", text: "Report the code.", when: "now" });
  assert.deepEqual(got.filter((f) => f.type === "verdict").map((f) => [f.id, f.verdict]), [["a1", "allow"], ["a2", "block"]]);
  assert.deepEqual(got.find((f) => f.type === "masked"), { type: "masked", id: "m1", texts: ["heading Welcome"] });
});

test("a turn that does not complete is reported as the run's error, and the run still ends", async () => {
  const { config, host, start, events } = await setup("partial", "round_limit");
  const run = await runTask(config, host, { id: "act/x", group: "act", prompt: "Do it.", start }, new AbortController().signal);
  assert.equal(run.error, "the agent's turn ended round_limit");
  assert.deepEqual(events, ["create act/x", "end act/x"]);
});

test("the engine sees none of the host's environment", async () => {
  process.env.HOST_ONLY_SECRET = "do-not-pass";
  const { config, host, start, root } = await setup();
  const probe = path.join(root, "env.json");
  config.engine = [process.execPath, "-e", `require("node:fs").writeFileSync(${JSON.stringify(probe)}, JSON.stringify(process.env)); process.stdout.write('{"type":"settled","says":0,"outcome":"completed"}\\n')`, "--"];
  await runTask(config, host, { id: "env", group: "act", prompt: "x", start }, new AbortController().signal);
  const env = JSON.parse(await fs.readFile(probe, "utf8")) as Record<string, string>;
  assert.equal(env.HOST_ONLY_SECRET, undefined);
  assert.equal(env.LINA_ENGINE_HOME, config.engineHome);
});
