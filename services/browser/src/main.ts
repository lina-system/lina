// The browser host daemon: `node src/main.ts [--host 127.0.0.1] [--port 7300]`, or BROWSER_HOST_ADDR and
// BROWSER_HOST_PORT. Prints `listening on <url>` once it accepts requests.
import { parseArgs } from "node:util";
import { chromium } from "playwright-core";
import { Runs } from "./run.ts";
import { createServer } from "./server.ts";

if (process.getuid?.() === 0) {
  console.error("refusing to start as root: Chromium's sandbox needs an unprivileged user");
  process.exit(1);
}

const { values } = parseArgs({ options: { host: { type: "string" }, port: { type: "string" } } });
const host = values.host ?? process.env.BROWSER_HOST_ADDR ?? "127.0.0.1";
const port = Number(values.port ?? process.env.BROWSER_HOST_PORT ?? "7300");
if (!Number.isInteger(port) || port < 0 || port > 65535) throw new Error("the port is a number from 0 to 65535");

// The sandbox is on unless the operator turns it off by name, for a verification container that forbids user
// namespaces. The Dockerfile never sets this.
const sandbox = process.env.BROWSER_HOST_UNSAFE_NO_SANDBOX !== "1";
if (!sandbox) console.error("warning: Chromium runs without its sandbox (BROWSER_HOST_UNSAFE_NO_SANDBOX=1)");
const browser = await chromium.launch({ chromiumSandbox: sandbox });
const runs = new Runs(browser);
const server = createServer(runs);
await new Promise<void>((resolve) => server.listen(port, host, resolve));
const address = server.address();
if (typeof address !== "object" || address === null) throw new Error("the server has no address");
console.log(`listening on http://${address.address.includes(":") ? `[${address.address}]` : address.address}:${address.port}`);

const stop = async () => {
  server.close();
  await runs.releaseAll();
  await browser.close();
  process.exit(0);
};
process.on("SIGINT", stop);
process.on("SIGTERM", stop);
