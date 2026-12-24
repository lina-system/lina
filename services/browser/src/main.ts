// The browser host daemon: `node src/main.ts [--host 127.0.0.1] [--port 7300]`, or BROWSER_HOST_ADDR and
// BROWSER_HOST_PORT. Prints `listening on <url>` once it accepts requests.
//
// `--desktop-apps <dir>` lets a run whose start names desktop apps start its own desktop from the executables in <dir>.
//
// Pages leave through the node's outbound gate, at the address and with the certificate authority the node gives every
// run in HTTP_PROXY and NODE_EXTRA_CA_CERTS. Without a gate that holds pages back, the daemon does not start.
//
// `POST /v1/tasks` needs the host's own agent: `--engine <lina-agent-runtime>` and `--model <id> --model-url <base URL>`,
// with the model's key, when it needs one, in BROWSER_HOST_MODEL_KEY. Without them that endpoint answers 501.
import { parseArgs } from "node:util";
import { launch } from "./egress.ts";
import { linuxDesktop } from "./linux/desktop.ts";
import { Runs } from "./run.ts";
import { createServer, type TaskAgent } from "./server.ts";

if (process.getuid?.() === 0) {
  console.error("refusing to start as root: Chromium's sandbox needs an unprivileged user");
  process.exit(1);
}

const { values } = parseArgs({
  options: {
    host: { type: "string" },
    port: { type: "string" },
    "desktop-apps": { type: "string" },
    engine: { type: "string" },
    "engine-home": { type: "string" },
    model: { type: "string" },
    "model-url": { type: "string" },
    "model-images": { type: "boolean" },
    "context-window": { type: "string" },
    "max-output": { type: "string" },
    "round-limit": { type: "string" },
  },
});
const host = values.host ?? process.env.BROWSER_HOST_ADDR ?? "127.0.0.1";
const port = Number(values.port ?? process.env.BROWSER_HOST_PORT ?? "7300");
if (!Number.isInteger(port) || port < 0 || port > 65535) throw new Error("the port is a number from 0 to 65535");

const gate = process.env.HTTP_PROXY;
if (!gate) {
  console.error("refusing to start: HTTP_PROXY names no outbound gate, and pages have no other way out");
  process.exit(1);
}
const browser = await launch(gate, process.env.NODE_EXTRA_CA_CERTS);
// Without its browser the daemon serves nothing; exit so the container's supervisor starts a fresh one.
browser.on("disconnected", () => {
  console.error("the browser disconnected");
  process.exit(1);
});
const runs = new Runs(browser, values["desktop-apps"] ? linuxDesktop(values["desktop-apps"]) : undefined);
const agent = taskAgent();
const server = createServer(runs, agent);
await new Promise<void>((resolve) => server.listen(port, host, resolve));
const address = server.address();
if (typeof address !== "object" || address === null) throw new Error("the server has no address");
// The engine runs beside the daemon and reaches it on loopback, whatever address the daemon serves outside.
if (agent) agent.url = `http://127.0.0.1:${address.port}`;
console.log(`listening on http://${address.address.includes(":") ? `[${address.address}]` : address.address}:${address.port}`);

const stop = async () => {
  server.close();
  await runs.releaseAll();
  await browser.close();
  process.exit(0);
};
process.on("SIGINT", stop);
process.on("SIGTERM", stop);

function taskAgent(): TaskAgent | undefined {
  if (!values.engine && !values.model) return undefined;
  if (!values.engine || !values.model || !values["model-url"]) throw new Error("the task agent needs --engine, --model and --model-url");
  const whole = (flag: string, fallback: number) => {
    const n = Number(values[flag as keyof typeof values] ?? fallback);
    if (!Number.isInteger(n) || n < 1) throw new Error(`--${flag} is a whole number above 0`);
    return n;
  };
  return {
    url: "",
    config: {
      engine: [values.engine],
      engineHome: values["engine-home"] ?? "/tmp/lina-agent-runtime-home",
      model: {
        id: values.model,
        baseUrl: values["model-url"],
        ...(process.env.BROWSER_HOST_MODEL_KEY ? { apiKey: process.env.BROWSER_HOST_MODEL_KEY } : {}),
        contextWindow: whole("context-window", 200_000),
        maxOutput: whole("max-output", 8_192),
        images: values["model-images"] ?? false,
      },
      roundLimit: whole("round-limit", 60),
    },
  };
}
