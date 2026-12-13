// A stand-in for `lina-engine lina` that plays one scripted turn over the wire protocol, so the host's agent can be
// tested without a model or an engine build. The host clears the engine's environment, so its script comes as
// arguments: `fake-engine.ts <log> <answer> <outcome> lina`. It writes every frame it receives to `<log>`.
import * as fs from "node:fs";
import { createInterface } from "node:readline";

const [log, answer, outcome] = process.argv.slice(2) as [string, string, string];
const send = (frame: object) => process.stdout.write(`${JSON.stringify(frame)}\n`);
const assistant = (text: string) =>
  send({ type: "line", line: JSON.stringify({ type: "message", message: { role: "assistant", content: [{ type: "text", text }] } }) });

send({ type: "hello", version: 1 });
for await (const line of createInterface({ input: process.stdin })) {
  const frame = JSON.parse(line) as { type: string; id?: string };
  fs.appendFileSync(log, `${line}\n`);
  if (frame.type === "say") {
    send({ type: "ask", id: "a1", call: "c1", tool: "browser", arguments: { action: "snapshot" }, tier: "read" });
    send({ type: "ask", id: "a2", call: "c2", tool: "bash", arguments: { command: "cat /etc/hostname" }, tier: "exec" });
    send({ type: "mask", id: "m1", texts: ["heading Welcome"], quote: { source: "browser", count: 1 } });
    send({ type: "usage", model: "m", input: 100, output: 7, cache_read: 20, cache_write: 3, started_at: 0, duration_ms: 1, failed: false });
    assistant("Looking.");
    send({ type: "usage", model: "m", input: 50, output: 5, cache_read: 0, cache_write: 0, started_at: 0, duration_ms: 1, failed: false });
    assistant(answer);
    send({ type: "settled", says: 1, outcome });
  }
}
