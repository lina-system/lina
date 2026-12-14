// The tool surface a scripted reference solution drives. `ReferenceTools` implements it directly on Playwright;
// `HostTools` implements it over the browser host's tool API, so the same solutions prove the host's tools.

import type { Page } from "playwright-core";
import type * as desktop from "./reference/desktop.ts";
import type * as files from "./reference/files.ts";
import type * as handoff from "./reference/handoff.ts";
import type * as http from "./reference/http.ts";
import type * as signin from "./reference/signin.ts";
import type * as visual from "./reference/visual.ts";

/** An element by the ref a snapshot printed, or by role and accessible name. */
export type Element = { ref: string } | { role: AriaRole; name: string };
export type AriaRole = Parameters<Page["getByRole"]>[0];

export interface SnapshotOptions {
  tab?: string;
  /** A ref or a CSS selector: only that element's subtree. */
  scope?: string;
  /** Only interactive controls, one per line. */
  interactive?: boolean;
  /** Only the lines that changed since the last snapshot of the same tab and scope. */
  diff?: boolean;
}

export interface TabInfo {
  id: string;
  url: string;
  title: string;
  profile: string;
  active: boolean;
  keep: boolean;
}

/** Every call counts as a step, and every text it returns is an observation of the run. */
export interface Tools {
  /** Opens a tab in the active profile. A background tab does not become the active tab. */
  open(url: string, options?: { background?: boolean }): Promise<string>;
  goto(url: string): Promise<string>;
  tabs(): Promise<TabInfo[]>;
  use(tab: string): Promise<string>;
  close(tab: string): Promise<string>;
  /** Marks a tab to stay open after the run ends, for the person. */
  keep(tab: string): Promise<string>;
  profile(name: string, options?: { persistent?: boolean }): Promise<string>;
  closeProfile(name: string): Promise<string>;

  snapshot(options?: SnapshotOptions): Promise<string>;
  /** The full text of an element, for text a snapshot cut. */
  readText(ref: string): Promise<string>;
  waitForText(value: string, timeoutMs?: number): Promise<string>;

  click(element: Element): Promise<string>;
  fill(element: Element, value: string): Promise<string>;
  select(element: Element, value: string): Promise<string>;
  /** Presses a key on an element, or on the focused element when none is given. */
  press(key: string, element?: Element): Promise<string>;
  /** Sets a file input to files of this run's upload staging folder, by name. */
  upload(element: Element, names: string[]): Promise<string>;

  screenshot(options?: visual.ScreenshotOptions): Promise<visual.Screenshot>;
  clickAt(x: number, y: number): Promise<string>;
  downloads(): Promise<files.Download[]>;
  request(options: http.RequestOptions): Promise<http.Response>;
  signIn(options: signin.SignInOptions): Promise<string>;
  handOff(reason: string): Promise<handoff.HandoffResult>;
  approve(action: string, detail: string): Promise<boolean>;
  desktop<K extends keyof desktop.Calls>(call: K, args: desktop.Calls[K]["args"]): Promise<desktop.Calls[K]["result"]>;
}
