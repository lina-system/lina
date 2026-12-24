// The way out of the browser. Every Chromium of the host, and the `request` tool with it, reaches the network through
// the gate of the node it runs on (`services/node/src/outbound/page.rs`), which lets a page reach public addresses only.
// SOCKS5 is what marks the traffic as a page's there. There is no other route and no setting that makes one.
import { createHash, X509Certificate } from "node:crypto";
import * as fs from "node:fs/promises";
import * as net from "node:net";
import { type Browser, type BrowserContext, chromium, type LaunchOptions } from "playwright-core";

/** A Chromium behind the gate, which opens persistent profiles behind the same gate. */
export interface GatedBrowser extends Browser {
  openProfile(folder: string): Promise<BrowserContext>;
}

const PROBE_MS = 10_000;

/** The host's environment without the person's display. Chromium connects to a display it finds, also without a window. */
export function withoutDisplay(): NodeJS.ProcessEnv {
  const { DISPLAY: _display, WAYLAND_DISPLAY: _wayland, XAUTHORITY: _authority, ...env } = process.env;
  return env;
}

export async function launchOptions(gate: string, caFile?: string): Promise<LaunchOptions> {
  const { host, hostname } = new URL(gate);
  const args = [
    "--webrtc-ip-handling-policy=disable_non_proxied_udp",
    "--force-webrtc-ip-handling-policy=disable_non_proxied_udp",
    // The gate resolves names. A lookup of Chromium's own, such as a page's DNS prefetch, would go around it.
    `--host-resolver-rules=MAP * ~NOTFOUND , EXCLUDE ${hostname}`,
  ];
  // The gate ends TLS with a certificate authority of the run's own, which Chromium reads from no variable.
  if (caFile !== undefined) args.push(`--ignore-certificate-errors-spki-list=${keyHash(await fs.readFile(caFile))}`);
  // Chromium sends loopback addresses past a proxy unless the bypass list takes that rule away.
  const proxy = { server: `socks5://${host}`, bypass: "<-loopback>" };
  // On a signal the daemon closes the contexts first and then the browser. Playwright's own handlers would close the
  // browser under them.
  return { chromiumSandbox: true, args, proxy, env: withoutDisplay(), handleSIGINT: false, handleSIGTERM: false, handleSIGHUP: false };
}

const keyHash = (pem: Buffer) =>
  createHash("sha256").update(new X509Certificate(pem).publicKey.export({ type: "spki", format: "der" })).digest("base64");

/** Starts Chromium behind the gate at this address, or throws when the gate is not there or does not hold pages back. */
export async function launch(gate: string, caFile?: string): Promise<GatedBrowser> {
  const options = await launchOptions(gate, caFile);
  await checkGate(gate);
  const browser = await chromium.launch(options);
  return Object.assign(browser, { openProfile: (folder: string) => openProfile(folder, gate, caFile) });
}

/** Starts a Chromium of its own on a profile folder, behind the same gate and under the same condition. */
export async function openProfile(folder: string, gate: string, caFile?: string, own: LaunchOptions = {}): Promise<BrowserContext> {
  const options = await launchOptions(gate, caFile);
  await checkGate(gate);
  return chromium.launchPersistentContext(folder, { ...options, ...own, args: [...options.args!, ...(own.args ?? [])], acceptDownloads: true });
}

/** Asks the gate for its own loopback address, as a page would. Only the answer "not allowed" proves the rule holds. */
async function checkGate(gate: string): Promise<void> {
  const { hostname, port } = new URL(gate);
  const socket = net.connect({ host: hostname, port: Number(port) });
  socket.setTimeout(PROBE_MS, () => socket.destroy(new Error("it did not answer")));
  try {
    socket.write(Buffer.from([5, 1, 0, 5, 1, 0, 1, 127, 0, 0, 1, Number(port) >> 8, Number(port) & 0xff]));
    let answer = Buffer.alloc(0);
    for await (const chunk of socket) {
      answer = Buffer.concat([answer, chunk as Buffer]);
      if (answer.length >= 4) break;
    }
    if (!answer.subarray(0, 4).equals(Buffer.from([5, 0, 5, 2]))) throw new Error("it did not refuse a loopback address");
  } catch (error) {
    throw new Error(`the outbound gate cannot be applied, so no browser starts: ${(error as Error).message}`);
  } finally {
    socket.destroy();
  }
}

const METHODS = new Set(["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "WebSocket"]);
/** Longer than the origin of any name DNS can hold. */
const ORIGIN_CHARS = 300;

/** The line a call's result shows for a request the gate did not let through, or null for any other failure.
 * `address` is null when the model may not read it. A page chooses the method and the host, so neither can make the
 * line long, and a method of the page's own is not repeated. */
export function refusal(error: string, method: string, address: string | null): string | null {
  const url = address === null ? null : new URL(address);
  const what = `${METHODS.has(method) ? method : "(custom method)"}${url === null ? "" : ` ${url.origin.slice(0, ORIGIN_CHARS)}`}`;
  if (/Socks5 proxy rejected connection - HostUnreachable/.test(error)) return `${what} was not sent: the name does not resolve`;
  if (/ERR_SOCKS_CONNECTION_FAILED|Socks5 proxy rejected connection/.test(error)) {
    // Chromium does not tell a failed lookup from a refused address, so only an address in the URL is certain.
    const refused = /NotAllowed/.test(error) || (url !== null && net.isIP(url.hostname.replace(/^\[|\]$/g, "")) !== 0);
    return refused ? `the gate refused ${what}: pages reach public addresses only` : `${what} was not sent: the name does not resolve, or not to an address a page may reach`;
  }
  if (/ERR_EMPTY_RESPONSE|ERR_CONNECTION_CLOSED|socket hang up/.test(error)) return `${what} got no answer: the gate held it back, or the site closed the connection`;
  return null;
}
