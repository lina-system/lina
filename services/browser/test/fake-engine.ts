// A stand-in for `lina-agent-runtime lina` that plays one scripted turn over the wire protocol, so the host's agent can be
// tested without a model or an engine build. The host clears the engine's environment, so its script comes as
// arguments: `fake-engine.ts <log> <answer> <outcome> lina`. It writes every frame it receives to `<log>`.
// Like the real engine it waits for each reply it needs (a verdict, a masked text) before it goes on, so a host that
// answers late or not at all stalls the turn. An outcome of `fail` reports its usage and then an `error` frame.
import * as fs from "node:fs";
import { createInterface } from "node:readline";

const [log, answer, outcome] = process.argv.slice(2) as [string, string, string];
const send = (frame: object) => process.stdout.write(`${JSON.stringify(frame)}\n`);
const assistant = (text: string) =>
  send({ type: "line", line: JSON.stringify({ type: "message", message: { role: "assistant", content: [{ type: "text", text }] } }) });

const input = createInterface({ input: process.stdin })[Symbol.asyncIterator]();
type Frame = { type: string; id?: string };
async function next(): Promise<Frame> {
  const { value, done } = await input.next();
  if (done) process.exit(3);
  fs.appendFileSync(log, `${value}\n`);
  return JSON.parse(value) as Frame;
}
/** Reads frames until the one of `type` for `id` arrives. */
async function reply(type: string, id: string): Promise<Frame> {
  for (;;) {
    const frame = await next();
    if (frame.type === type && frame.id === id) return frame;
  }
}

send({ type: "hello", version: 1 });
for (;;) {
  if ((await next()).type === "say") break;
}
send({ type: "ask", id: "a1", call: "c1", tool: "browser", arguments: { action: "snapshot" }, tier: "read" });
send({ type: "ask", id: "a2", call: "c2", tool: "bash", arguments: { command: "cat /etc/hostname" }, tier: "exec" });
await reply("verdict", "a1");
await reply("verdict", "a2");
send({ type: "mask", id: "m1", texts: ["heading Welcome", "second text"], quote: { source: "browser", count: 1 } });
await reply("masked", "m1");
send({ type: "usage", model: "m", input: 100, output: 7, cache_read: 20, cache_write: 3, started_at: 0, duration_ms: 1, failed: false });
assistant("Looking.");
send({ type: "usage", model: "m", input: 50, output: 5, cache_read: 0, cache_write: 0, started_at: 0, duration_ms: 1, failed: false });
assistant(answer);
if (outcome === "fail") send({ type: "error", name: "crashed", message: "the model gateway fell over" });
else send({ type: "settled", says: 1, outcome });
for (;;) await next();
