// A signed-in run (lina#168): the host serves one run, on the one browser profile its lease names. The node that holds
// the profile starts the host and writes one JSON line to its stdin, so nothing the run can reach names a folder.
// Chromium is stopped by closing it, never killed, because only a clean exit writes the last cookies to the folder.
import * as fs from "node:fs/promises";
import * as path from "node:path";
import type { BrowserContext } from "playwright-core";
import * as egress from "./egress.ts";
import { startDisplay } from "./linux/desktop.ts";
import { ToolError } from "./protocol.ts";

/** `BrowserLease` in contracts/openapi/platform-node.yaml. */
export interface Lease {
  run: string;
  claim_generation: number;
  profile: string;
  profile_generation: number;
  sites: string[];
  /** Seconds since the epoch. */
  expires_at: number;
  headed: boolean;
}

export interface Leased {
  lease: Lease;
  /** The profile's folder, which only the node names. */
  folder: string;
  /** Where the run's downloads go. It ends with the run. */
  run_dir: string;
}

const whole = (value: unknown): value is number => Number.isSafeInteger(value) && (value as number) > 0;

export function parseLeased(line: string): Leased {
  const o = JSON.parse(line) as { lease?: Partial<Lease>; folder?: unknown; run_dir?: unknown };
  const l = o.lease;
  const ok =
    typeof l?.run === "string" && typeof l.profile === "string" && whole(l.claim_generation) && whole(l.profile_generation) && whole(l.expires_at) &&
    Array.isArray(l.sites) && l.sites.length > 0 && l.sites.every((s) => typeof s === "string" && URL.parse(s)?.origin === s) &&
    typeof o.folder === "string" && path.isAbsolute(o.folder) && typeof o.run_dir === "string" && path.isAbsolute(o.run_dir);
  if (!ok) throw new Error("the lease is not one the node writes");
  return { lease: { ...(l as Lease), headed: l.headed === true }, folder: o.folder as string, run_dir: o.run_dir as string };
}

/** The run's id in the host's API. It names the claim and the profile generation, so a request made for an earlier
 * assignment finds no run. */
export const runId = (lease: Lease) => `${lease.run}.${lease.claim_generation}.${lease.profile_generation}`;

/** Whether the model may name this address in a signed-in run: a leased site, or a subdomain of one. A page may lead
 * elsewhere by itself, as a sign-in through another service does. */
export function onSite(lease: Lease, address: string): boolean {
  const url = URL.parse(address);
  return url !== null && lease.sites.some((site) => {
    const allowed = new URL(site);
    return url.protocol === allowed.protocol && url.port === allowed.port && (url.hostname === allowed.hostname || url.hostname.endsWith(`.${allowed.hostname}`));
  });
}

/** Answers that say a site does not want this visitor. */
const DENIED = new Set([401, 403, 429]);
const MAX_DENIALS = 3;

/** What a lease allows a call to do. */
export class LeaseRules {
  readonly lease: Lease;
  #denials = 0;

  constructor(lease: Lease) {
    this.lease = lease;
  }

  /** Every call, before it is served. */
  check(): void {
    if (Date.now() >= this.lease.expires_at * 1000) throw new ToolError("the run's time on this browser profile is over; no call is served");
  }

  /** An address the model names. After repeated denials nothing more is sent: another try, or a try from a new
   * profile, is what makes a site lock an account. */
  visit(address: string): void {
    if (!onSite(this.lease, address)) throw new ToolError(`refused: this browser is signed in to ${this.lease.sites.join(", ")} only; ${URL.parse(address)?.origin ?? address} is not part of it`);
    if (this.#denials >= MAX_DENIALS) {
      throw new ToolError(`the site denied access ${MAX_DENIALS} times in a row, so nothing more is sent to it in this run. The profile stays as it is. Say in the result that the site denied access.`);
    }
  }

  answered(address: string, status: number): void {
    if (!onSite(this.lease, address)) return;
    if (DENIED.has(status)) this.#denials++;
    else if (status < 400) this.#denials = 0;
  }
}

/** A page can go from address to address without end, so a run names only this many. */
const MAX_PAGES = 500;
const PAGE_CHARS = 2_000;

/** Hears each page a tab goes to and prints `page <origin and path>` for the node. */
export function visits(print: (line: string) => void): (address: string) => void {
  let last = "";
  let named = 0;
  return (address) => {
    const url = new URL(address);
    if (url.protocol !== "https:" && url.protocol !== "http:") return;
    // A query or fragment can carry a token of the session.
    const page = `${url.origin}${url.pathname}`.slice(0, PAGE_CHARS);
    if (page === last || named === MAX_PAGES) return;
    last = page;
    named++;
    print(`page ${page}`);
  };
}

/** Opens Chromium on the profile's folder, behind the node's gate. A window goes to a display of its own. */
export async function openProfile(leased: Leased, gate: string, caFile?: string): Promise<{ context: BrowserContext; closeDisplay(): Promise<void> }> {
  const stat = await fs.lstat(leased.folder);
  if (!stat.isDirectory() || (stat.mode & 0o777) !== 0o700) throw new Error("the profile folder is not a private folder");
  const args = ["--remote-debugging-address=127.0.0.1", "--remote-debugging-port=0"];
  if (!leased.lease.headed) return { context: await egress.openProfile(leased.folder, gate, caFile, { args }), closeDisplay: async () => {} };
  const display = await startDisplay();
  try {
    const { WAYLAND_DISPLAY: _, ...env } = process.env;
    const context = await egress.openProfile(leased.folder, gate, caFile, { args, headless: false, env: { ...env, ...display.env } });
    return { context, closeDisplay: display.close };
  } catch (error) {
    await display.close();
    throw error;
  }
}
