// Behaviour of a run's desktop through `Run.call`, with a fake backend and a fake control server. No browser starts:
// a desktop call never touches a page.
import * as assert from "node:assert/strict";
import * as http from "node:http";
import type { AddressInfo } from "node:net";
import { after, afterEach, before, describe, it } from "node:test";
import type { GatedBrowser } from "../src/egress.ts";
import type { AccessibleNode, DesktopBackend } from "../src/desktop.ts";
import type { Start } from "../src/protocol.ts";
import { Run } from "../src/run.ts";

const node = (id: string, role: string, name: string, extra: Partial<AccessibleNode> = {}): AccessibleNode => ({
  id,
  role,
  name,
  states: [],
  actions: [],
  bounds: { x: 0, y: 0, width: 10, height: 10 },
  children: [],
  ...extra,
});

/** The desktop of one test: an editor in front of a notes window. `calls` lists what reached the backend, tree reads aside. */
class FakeDesktop implements DesktopBackend {
  calls: string[] = [];
  closed = false;
  active = "editor";
  /** The next tree read waits for this. */
  gate: Promise<void> | null = null;

  async tree(): Promise<AccessibleNode[]> {
    const gate = this.gate;
    this.gate = null;
    await gate;
    return [
      node("editor", "frame", "Editor", {
        states: this.active === "editor" ? ["active", "showing"] : ["showing"],
        children: [
          node("ok", "push button", "OK", { actions: ["click"], states: ["enabled", "focused"] }),
          node("secret", "password text", "Passphrase", { text: "hunter2", states: ["editable"] }),
        ],
      }),
      node("notes", "frame", "Notes", { states: this.active === "notes" ? ["active"] : [] }),
    ];
  }
  async doAction(id: string, action: string) {
    this.calls.push(`do ${id} ${action}`);
  }
  async setText(id: string, text: string) {
    this.calls.push(`setText ${id} ${text}`);
  }
  async focus(id: string) {
    this.calls.push(`focus ${id}`);
    this.active = id;
  }
  async key(combo: string) {
    this.calls.push(`key ${combo}`);
  }
  async type(text: string) {
    this.calls.push(`type ${text}`);
  }
  async click(x: number, y: number) {
    this.calls.push(`click ${x},${y}`);
  }
  async close() {
    this.closed = true;
  }
}

const fakeBrowser = { newContext: async () => ({ setDefaultTimeout() {}, on() {}, close: async () => {} }) } as unknown as GatedBrowser;

describe("a run's desktop", () => {
  let server: http.Server;
  let control: string;
  /** Open hand-overs wait for this; a test calls it to give the desktop back. */
  let giveBack: () => void;
  let handoffs: unknown[];
  let handoffReturned: Promise<void>;
  /** What the person answers when they end a hand-over, one per hand-over; `true` once the list is empty. */
  let returns: boolean[];

  before(async () => {
    server = http.createServer(async (req, res) => {
      const chunks: Buffer[] = [];
      for await (const chunk of req) chunks.push(chunk as Buffer);
      handoffs.push(JSON.parse(Buffer.concat(chunks).toString("utf8")));
      await handoffReturned;
      res.writeHead(200, { "content-type": "application/json" }).end(JSON.stringify({ returned: returns.shift() ?? true }));
    });
    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
    control = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
  });
  after(() => server.close());

  let desktop: FakeDesktop;
  let launches: number;
  let run: Run;
  afterEach(() => run.release());

  async function open(apps: string[] | undefined = ["editor"]): Promise<Run> {
    desktop = new FakeDesktop();
    launches = 0;
    handoffs = [];
    returns = [];
    const { promise, resolve } = Promise.withResolvers<void>();
    handoffReturned = promise;
    giveBack = resolve;
    const start: Start = { url: "about:blank", origins: { a: "", b: "" }, control, runDir: "/tmp/unused", ...(apps ? { desktop: { apps } } : {}) };
    run = await Run.create("desk", start, fakeBrowser, async () => {
      launches++;
      return desktop;
    });
    return run;
  }
  const idOf = (text: string, role: string, name: string) => new RegExp(`${role} "${name}" \\[id=(d\\d+)\\]`).exec(text)![1]!;

  it("refuses an input that arrives while the person holds the desktop, and sends nothing to the backend", async () => {
    await open();
    const tree = await run.call({ action: "desktop_tree" });
    const ok = idOf(tree.text, "push button", "OK");
    const away = run.call({ action: "hand_off", reason: "enter the passphrase" });
    await assert.rejects(run.call({ action: "desktop_do", node: ok, do: "click" }), /person holds the desktop/);
    await assert.rejects(run.call({ action: "desktop_type", text: "x" }), /person holds the desktop/);
    giveBack();
    await away;
    assert.deepEqual(desktop.calls, []);
    assert.equal(run.steps, 4, "a refused call still counts as a step");
    assert.match(run.observations.at(-2)!.text, /^error: the person holds the desktop/);
  });

  it("refuses an input queued before the hand-over and runs the first input after the return", async () => {
    await open();
    await run.call({ action: "desktop_tree" });
    let release!: () => void;
    desktop.gate = new Promise<void>((resolve) => (release = resolve));
    const slowRead = run.call({ action: "desktop_tree" });
    const queued = run.call({ action: "desktop_key", key: "ctrl+s" });
    const away = run.call({ action: "hand_off", reason: "unlock" });
    release();
    await assert.rejects(slowRead, /handed to a person while it was read/);
    await assert.rejects(queued, /handed to a person while this call waited/);
    assert.deepEqual(desktop.calls, []);
    giveBack();
    assert.match((await away).text, /gave the desktop back/);
    await run.call({ action: "desktop_key", key: "ctrl+s" });
    assert.deepEqual(desktop.calls, ["key ctrl+s"]);
  });

  it("refuses an id from before a hand-over and accepts the id of the tree the hand-over returned", async () => {
    await open();
    const before = idOf((await run.call({ action: "desktop_tree" })).text, "push button", "OK");
    const away = run.call({ action: "hand_off", reason: "unlock" });
    giveBack();
    const returned = await away;
    await assert.rejects(run.call({ action: "desktop_do", node: before, do: "click" }), /read the tree again/);
    assert.deepEqual(desktop.calls, []);
    const fresh = idOf(returned.text, "push button", "OK");
    assert.notEqual(fresh, before);
    await run.call({ action: "desktop_do", node: fresh, do: "click" });
    assert.deepEqual(desktop.calls, ["do ok click"]);
  });

  it("keeps refusing input when a hand-over ends without the person giving the desktop back", async () => {
    await open();
    await run.call({ action: "desktop_tree" });
    returns = [false];
    giveBack();
    const kept = await run.call({ action: "hand_off", reason: "unlock" });
    assert.match(kept.text, /did not give the desktop back/);
    await assert.rejects(run.call({ action: "desktop_key", key: "ctrl+s" }), /person holds the desktop/);
    await assert.rejects(run.call({ action: "desktop_focus", window: "d1" }), /person holds the desktop/);
    assert.deepEqual(desktop.calls, []);
    const back = await run.call({ action: "hand_off", reason: "unlock again" });
    assert.match(back.text, /gave the desktop back/);
    await run.call({ action: "desktop_key", key: "ctrl+s" });
    assert.deepEqual(desktop.calls, ["key ctrl+s"]);
  });

  it("accepts no id from a tree read that a hand-over overtook", async () => {
    await open();
    let release!: () => void;
    desktop.gate = new Promise<void>((resolve) => (release = resolve));
    const slowRead = run.call({ action: "desktop_tree" });
    const away = run.call({ action: "hand_off", reason: "unlock" });
    release();
    const stale = await slowRead.then((r) => idOf(r.text, "push button", "OK"), () => null);
    giveBack();
    const returned = await away;
    if (stale !== null) await assert.rejects(run.call({ action: "desktop_do", node: stale, do: "click" }), /read the tree again|no node/);
    assert.deepEqual(desktop.calls, []);
    const fresh = idOf(returned.text, "push button", "OK");
    assert.notEqual(fresh, stale);
    await run.call({ action: "desktop_do", node: fresh, do: "click" });
    assert.deepEqual(desktop.calls, ["do ok click"]);
  });

  it("refuses desktop_key and desktop_type when the active window is not the one the agent read", async () => {
    await open();
    await run.call({ action: "desktop_tree" });
    desktop.active = "notes";
    await assert.rejects(run.call({ action: "desktop_key", key: "ctrl+s" }), (e: Error) => /Notes/.test(e.message) && /Editor/.test(e.message));
    await assert.rejects(run.call({ action: "desktop_type", text: "hello" }), /Notes/);
    assert.deepEqual(desktop.calls, []);
  });

  it("starts no desktop for a run that never makes a desktop call", async () => {
    await open();
    await run.call({ action: "tabs" });
    const away = run.call({ action: "hand_off", reason: "sign in" });
    giveBack();
    const result = await away;
    assert.equal(launches, 0);
    assert.deepEqual(handoffs, [{ reason: "sign in", url: "" }]);
    assert.deepEqual(result.value, { returned: true, url: "" });
    await run.call({ action: "desktop_tree" });
    assert.equal(launches, 1);
    await run.release();
    assert.equal(desktop.closed, true);
  });

  it("never shows the text of a password node, in the text or in the value", async () => {
    await open();
    const tree = await run.call({ action: "desktop_tree" });
    const away = run.call({ action: "hand_off", reason: "unlock" });
    giveBack();
    const returned = await away;
    for (const result of [tree, returned]) {
      assert.match(result.text, /password text "Passphrase"/);
      assert.doesNotMatch(JSON.stringify(result), /hunter2/);
    }
  });
});
