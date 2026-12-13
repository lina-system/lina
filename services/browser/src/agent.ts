// The host's own agent for `POST /v1/tasks`: one `lina-engine lina` process per task, driven over the engine's
// wire protocol (docs/core/engine.md). The host stands where the core stands in a real deployment: it opens the
// session with the run's browser, answers every `ask`, and reads the answer and the token usage back. Only the
// `browser` tool is allowed; every other tool call is refused, so a task is solved through the browser or not at all.

import { spawn } from "node:child_process";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import { createInterface } from "node:readline";
import type { Observation, Start, TaskRun, Tokens } from "./protocol.ts";

export interface ModelSpec {
  id: string;
  /** An OpenAI-compatible chat completions base URL, such as `http://127.0.0.1:4000/v1`. */
  baseUrl: string;
  apiKey?: string;
  contextWindow: number;
  maxOutput: number;
  images: boolean;
}

export interface AgentConfig {
  /** The engine command, such as `["/opt/lina/lina-engine"]` or `["bun", "engine/lina/bin.ts"]`. */
  engine: string[];
  /** Holds the engine's state and native add-on, shared by every task. */
  engineHome: string;
  model: ModelSpec;
  /** Most model requests one task may make. */
  roundLimit: number;
}

export interface TaskRequest {
  id: string;
  group: string;
  prompt: string;
  start: Start;
}

/** What the agent needs of the run registry. */
export interface RunHost {
  readonly url: string;
  create(id: string, start: Start): Promise<void>;
  end(id: string): Promise<{ steps: number; observations: Observation[] }>;
}

type Frame = { type: string } & Record<string, unknown>;

const SYSTEM_PROMPT = await fs.readFile(new URL("./agent.md", import.meta.url), "utf8");
/** The engine's session id names a folder: letters, digits and hyphens. */
const sessionOf = (id: string) => `task-${id.replace(/[^A-Za-z0-9]+/g, "-").replace(/^-+|-+$/g, "")}`.slice(0, 120);

export async function runTask(config: AgentConfig, host: RunHost, task: TaskRequest, signal: AbortSignal): Promise<TaskRun> {
  await host.create(task.id, task.start);
  const outcome = await converse(config, host, task, signal).catch((error: unknown) => ({
    answer: null,
    tokens: null,
    error: error instanceof Error ? error.message : String(error),
  }));
  const { steps, observations } = await host.end(task.id);
  return {
    answer: outcome.answer,
    steps,
    modelTokens: outcome.tokens,
    observations,
    ...(outcome.error !== undefined && { error: outcome.error }),
  };
}

interface Outcome {
  answer: string | null;
  tokens: Tokens | null;
  error?: string;
}

async function converse(config: AgentConfig, host: RunHost, task: TaskRequest, signal: AbortSignal): Promise<Outcome> {
  const scratch = path.join(task.start.runDir, "agent");
  await fs.mkdir(scratch, { recursive: true });
  const [command, ...args] = config.engine;
  const child = spawn(command!, [...args, "lina"], {
    cwd: scratch,
    stdio: ["pipe", "pipe", "pipe"],
    // The engine gets no variable of the host's own: no key or token reaches it but the model's, in `open`.
    env: {
      PATH: process.env.PATH ?? "/usr/bin:/bin",
      HOME: config.engineHome,
      TMPDIR: scratch,
      LANG: "C.UTF-8",
      LINA_ENGINE_HOME: config.engineHome,
      LINA_ENGINE_NATIVES_DIR: path.join(config.engineHome, "natives"),
    },
  });
  let stderr = "";
  child.stderr.on("data", (chunk: Buffer) => {
    stderr = (stderr + chunk.toString("utf8")).slice(-4096);
  });
  const send = (frame: Frame) => child.stdin.write(`${JSON.stringify(frame)}\n`);
  const exited = new Promise<number | null>((resolve) => child.on("close", resolve));
  const stop = () => {
    send({ type: "stop" });
    setTimeout(() => child.kill("SIGKILL"), 1_000).unref();
  };
  signal.addEventListener("abort", stop, { once: true });

  const tokens: Tokens = { input: 0, output: 0 };
  let called = false;
  let answer: string | null = null;
  try {
    for await (const line of createInterface({ input: child.stdout })) {
      const frame = JSON.parse(line) as Frame;
      switch (frame.type) {
        case "hello":
          send(openFrame(config, host, task));
          send({ type: "say", text: task.prompt, when: "now" });
          break;
        case "ask":
          send(
            frame.tool === "browser"
              ? { type: "verdict", id: frame.id, verdict: "allow" }
              : { type: "verdict", id: frame.id, verdict: "block", reason: "Only the browser tool is available in this run." },
          );
          break;
        case "tool_call":
          send({ type: "tool_result", id: frame.id, text: "This run offers no host tools.", is_error: true });
          break;
        case "mask":
          // No secret of this host reaches a run, so there is nothing to redact.
          send({ type: "masked", id: frame.id, texts: frame.texts });
          break;
        case "usage":
          called = true;
          tokens.input += Number(frame.input) + Number(frame.cache_read ?? 0) + Number(frame.cache_write ?? 0);
          tokens.output += Number(frame.output);
          break;
        case "line":
          answer = lastAnswer(String(frame.line)) ?? answer;
          break;
        case "settled": {
          const error = frame.error as { message?: string } | undefined;
          return {
            answer,
            tokens: called ? tokens : null,
            ...(frame.outcome !== "completed" && { error: `the agent's turn ended ${String(frame.outcome)}${error?.message ? `: ${error.message}` : ""}` }),
          };
        }
        case "error":
          throw new Error(`the engine failed (${String(frame.name)}): ${String(frame.message)}`);
      }
    }
    throw new Error(`the engine exited with ${await exited} before the turn settled: ${stderr.trim().split("\n").at(-1) ?? ""}`);
  } finally {
    signal.removeEventListener("abort", stop);
    // The run ends only after its engine is gone, so no late call can reach a released run.
    child.stdin.end();
    const kill = setTimeout(() => child.kill("SIGKILL"), 5_000);
    await exited;
    clearTimeout(kill);
  }
}

function openFrame(config: AgentConfig, host: RunHost, task: TaskRequest): Frame {
  const m = config.model;
  return {
    type: "open",
    version: 1,
    system_prompt: SYSTEM_PROMPT,
    tools: [],
    models: [
      {
        id: m.id,
        api: "openai-completions",
        base_url: m.baseUrl,
        ...(m.apiKey !== undefined && { api_key: m.apiKey }),
        context_window: m.contextWindow,
        max_output: m.maxOutput,
        reasoning: false,
        images: m.images,
      },
    ],
    model: m.id,
    effort: "none",
    session: sessionOf(task.id),
    mcp_servers: [],
    result_max: 32_000,
    // The engine takes no zero here; `task` is refused at the `ask` anyway, so no subagent ever starts.
    subagents: { depth: 1, at_once: 1, answers: 1, turn_requests: 1 },
    agents: [],
    round_limit: config.roundLimit,
    browser: { url: host.url, run: task.id },
  };
}

/** The text of an assistant message in a session line, when the line holds one with text. */
function lastAnswer(line: string): string | null {
  const parsed = JSON.parse(line) as { type?: string; message?: { role?: string; content?: Array<{ type: string; text?: string }> } };
  if (parsed.type !== "message" || parsed.message?.role !== "assistant") return null;
  const text = (parsed.message.content ?? [])
    .filter((part) => part.type === "text")
    .map((part) => part.text ?? "")
    .join("\n")
    .trim();
  return text === "" ? null : text;
}
