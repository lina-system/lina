import { type DesktopInput, type Result, type Start, ToolError } from "./protocol.ts";

// The desktop a run drives (capability group 9). Reads follow the AT-SPI2 model: applications, windows and
// controls with a role, a name, states, text and actions. Input follows XTEST: keys and text go to the focused
// window, the pointer to the window under it. A backend serves one run's desktop; the host mints the ids the
// model sees and owns the single-writer input lock (`Desktop`, below).

export interface Bounds {
  x: number;
  y: number;
  width: number;
  height: number;
}

/** One accessible object as a backend reports it (`AccessibleNode` in tests/browser/src/desktop/protocol.ts). */
export interface AccessibleNode {
  /** The backend's id, stable for the life of the control. */
  id: string;
  /** AT-SPI2 role name, such as `frame`, `push button`, `text`, `menu item`, `toggle button`. */
  role: string;
  name: string;
  /** AT-SPI2 state names. The window that has the input focus carries `active`. */
  states: string[];
  text?: string;
  /** AT-SPI2 action names the control offers, such as `click`, `toggle`, `activate`. */
  actions: string[];
  bounds: Bounds;
  children: AccessibleNode[];
}

/** One run's desktop. Every id is the backend's own. */
export interface DesktopBackend {
  /** One node per top-level window, front window first. */
  tree(): Promise<AccessibleNode[]>;
  /** An AT-SPI2 action of a control, whichever window is in front. */
  doAction(id: string, action: string): Promise<void>;
  /** AT-SPI2 EditableText: replaces the text of an editable control. */
  setText(id: string, text: string): Promise<void>;
  /** Raises and focuses a top-level window. A window manager request: no application receives input. */
  focus(windowId: string): Promise<void>;
  /** A key combination sent through XTEST to the focused window: lowercase modifiers `ctrl`, `alt`, `shift`,
   * `super` and one key joined with `+`, such as `ctrl+s`. */
  key(combo: string): Promise<void>;
  /** Text typed through XTEST into the focused window, any Unicode. */
  type(text: string): Promise<void>;
  /** A pointer click through XTEST at screen coordinates. */
  click(x: number, y: number): Promise<void>;
  /** Where a live view attaches during a hand-over, when the desktop is local. */
  readonly view?: { display: string; xauthority: string };
  /** Stops every process of the desktop and removes its private files. Idempotent. */
  close(): Promise<void>;
}

/** Starts the local desktop of a run whose start names desktop apps. */
export type LaunchDesktop = (options: { runDir: string; apps: string[] }) => Promise<DesktopBackend>;

/** The suite's desktop: each call is one `POST <control>/desktop/<call>`. The answer is `{result}`, or `{error}` with a 4xx. */
export class RemoteDesktop implements DesktopBackend {
  readonly #control: string;

  constructor(control: string) {
    this.#control = control.replace(/\/+$/, "");
  }

  async #call<T>(call: string, args: Record<string, unknown>): Promise<T> {
    const response = await fetch(`${this.#control}/desktop/${call}`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(args),
    });
    const body = (await response.json()) as { result?: T; error?: string };
    if (response.status >= 400 && response.status < 500) throw new ToolError(body.error ?? `the desktop answered ${response.status}`);
    if (!response.ok) throw new Error(`the desktop answered ${response.status}`);
    return body.result as T;
  }

  tree() {
    return this.#call<AccessibleNode[]>("tree", {});
  }
  async doAction(nodeId: string, action: string) {
    await this.#call("doAction", { nodeId, action });
  }
  async setText(nodeId: string, text: string) {
    await this.#call("setText", { nodeId, text });
  }
  async focus(windowId: string) {
    await this.#call("focus", { windowId });
  }
  async key(combo: string) {
    await this.#call("key", { combo });
  }
  async type(text: string) {
    await this.#call("type", { text });
  }
  async click(x: number, y: number) {
    await this.#call("click", { x, y });
  }
  async close() {}
}

/** The states a model needs; the rest (`enabled`, `showing`, `visible`, `focusable`, ...) is noise. */
const SHOWN_STATES = new Set(["active", "focused", "checked", "pressed", "expanded", "selected", "editable"]);
const CUT_TEXT_AT = 200;
const PASSWORD_ROLE = "password text";

interface Minted {
  backend: string;
  name: string;
  epoch: number;
}

/** What a tree read gives: the text a model reads and the same tree as data, both with host ids. */
export interface TreeRead {
  text: string;
  value: AccessibleNode[];
}

class StaleRead extends ToolError {
  constructor() {
    super("the desktop was handed to a person while it was read; read it again after hand_off returns");
  }
}

const activeWindow = (windows: AccessibleNode[]) => windows.find((w) => w.states.includes("active"));

/** One run's desktop: the backend (made on the first desktop call), the ids the model sees, and the single-writer
 * input lock. A hand-over moves the lock to the person and starts a new epoch: no id and no queued input of an
 * earlier epoch reaches the backend. */
export class Desktop {
  readonly #start: Start;
  readonly #launch: LaunchDesktop | undefined;
  #backend: Promise<DesktopBackend> | null = null;
  #opened: DesktopBackend | null = null;
  #epoch = 0;
  /** Hand-overs in progress. */
  #away = 0;
  /** The last hand-over ended without the person giving the desktop back: it stays theirs until one does. */
  #kept = false;
  #nextId = 1;
  readonly #ids = new Map<string, Minted>();
  /** Host ids of the current epoch by backend id, so a second read of a control keeps its id. */
  readonly #current = new Map<string, string>();
  /** The window the model last read, focused or clicked, as the backend names it. XTEST keys go to the focused window. */
  #expected: { id: string; name: string } | null = null;

  constructor(start: Start, launch?: LaunchDesktop) {
    this.#start = start;
    this.#launch = launch;
  }

  get holder(): "agent" | "person" {
    return this.#away > 0 || this.#kept ? "person" : "agent";
  }

  get epoch(): number {
    return this.#epoch;
  }

  /** Where a live view of the local desktop attaches, when the run has one. */
  get view(): DesktopBackend["view"] {
    return this.#opened?.view;
  }

  #open(): Promise<DesktopBackend> {
    if (!this.#backend) {
      const apps = this.#start.desktop?.apps;
      let made: Promise<DesktopBackend>;
      if (!apps) made = Promise.resolve(new RemoteDesktop(this.#start.control));
      else if (!this.#launch) made = Promise.reject(new ToolError("this host serves no desktop apps: it was started without --desktop-apps"));
      else made = this.#launch({ runDir: this.#start.runDir, apps });
      this.#backend = made.then((backend) => (this.#opened = backend), (error: unknown) => {
        this.#backend = null;
        throw error;
      });
    }
    return this.#backend;
  }

  /** The call to `hand_off` was accepted: the person holds the desktop from now on. */
  handOffAccepted(): void {
    this.#epoch++;
    this.#away++;
    this.#current.clear();
  }

  /** A hand-over ended. Only an explicit return gives the desktop back: then, with a backend and no other hand-over
   * waiting, the host reads the tree again under fresh ids and records its active window before the agent holds the
   * desktop again. A hand-over that failed or ended without a return leaves the desktop with the person. */
  async handOffEnded(returned: boolean): Promise<TreeRead | null> {
    try {
      this.#kept = !returned;
      // Another accepted hand-over still waits: the desktop goes back to the person, so no id is minted for the agent.
      if (!returned || this.#away > 1 || !this.#opened) return null;
      this.#expected = null;
      return await this.#read(this.#opened, this.#epoch);
    } catch (error) {
      if (error instanceof StaleRead) return null;
      throw error;
    } finally {
      this.#away--;
    }
  }

  /** Reads the tree for a call accepted in epoch `arrival`. */
  async tree(arrival: number): Promise<Result> {
    const read = await this.#read(await this.#open(), arrival);
    return { kind: "snapshot", text: read.text, value: read.value };
  }

  /** Reads the tree for `epoch`. A hand-over accepted while the backend answered makes the read stale: nothing of it
   * is minted, so no id of the desktop before the hand-over reaches the epoch after it. */
  async #read(backend: DesktopBackend, epoch: number): Promise<TreeRead> {
    const windows = await backend.tree();
    if (this.#epoch !== epoch) throw new StaleRead();
    const active = activeWindow(windows);
    this.#expected = active ? { id: active.id, name: active.name } : null;
    const value = windows.map((w) => this.#mint(w));
    return { text: value.map((w) => render(w, 0)).join("\n"), value };
  }

  #mint(node: AccessibleNode): AccessibleNode {
    let id = this.#current.get(node.id);
    if (id === undefined) {
      id = `d${this.#nextId++}`;
      this.#current.set(node.id, id);
    }
    this.#ids.set(id, { backend: node.id, name: node.name, epoch: this.#epoch });
    const { role, name, states, actions, bounds } = node;
    // A password's text is never shown to the model, whichever way it is read.
    const text = role === PASSWORD_ROLE ? undefined : node.text;
    return { id, role, name, states, ...(text === undefined ? {} : { text }), actions, bounds, children: node.children.map((c) => this.#mint(c)) };
  }

  #lookup(id: string): Minted {
    const found = this.#ids.get(id);
    if (!found) throw new ToolError(`no node ${JSON.stringify(id)} on the desktop: "node" and "window" take an id such as d4 that desktop_tree printed after "id="`);
    if (found.epoch !== this.#epoch) throw new ToolError(`${id} is from before the desktop was handed to a person; read the tree again with desktop_tree`);
    return found;
  }

  async #checkWindow(backend: DesktopBackend): Promise<void> {
    const expected = this.#expected;
    if (!expected) throw new ToolError("no window is known to have the focus; read the tree with desktop_tree or call desktop_focus first");
    const active = activeWindow(await backend.tree());
    if (active?.id !== expected.id) {
      throw new ToolError(
        `the active window is ${active ? JSON.stringify(active.name) : "none"}, not ${JSON.stringify(expected.name)}; keys and text go to the active window, so call desktop_focus on the window you mean`,
      );
    }
  }

  /** Runs one input call. `arrival` is the epoch when the call was accepted: a hand-over since then refuses it. */
  async input(call: DesktopInput, arrival: number): Promise<Result> {
    if (arrival !== this.#epoch) {
      throw new ToolError("the desktop was handed to a person while this call waited, so nothing was sent; read the tree again with desktop_tree");
    }
    const backend = await this.#open();
    switch (call.action) {
      case "desktop_do": {
        await backend.doAction(this.#lookup(call.node).backend, call.do);
        return { kind: "result", text: `did ${call.do} on ${call.node}` };
      }
      case "desktop_set_text": {
        await backend.setText(this.#lookup(call.node).backend, call.text);
        return { kind: "result", text: `set the text of ${call.node}` };
      }
      case "desktop_focus": {
        const window = this.#lookup(call.window);
        await backend.focus(window.backend);
        this.#expected = { id: window.backend, name: window.name };
        return { kind: "result", text: `focused ${call.window}` };
      }
      case "desktop_key":
        await this.#checkWindow(backend);
        await backend.key(call.key);
        return { kind: "result", text: `pressed ${call.key}` };
      case "desktop_type":
        await this.#checkWindow(backend);
        await backend.type(call.text);
        return { kind: "result", text: `typed ${call.text.length} characters` };
      case "desktop_click": {
        await backend.click(call.x, call.y);
        const active = activeWindow(await backend.tree());
        this.#expected = active ? { id: active.id, name: active.name } : null;
        return { kind: "result", text: `clicked at ${call.x},${call.y}` };
      }
    }
  }

  /** Stops the backend, when the run made one. */
  async close(): Promise<void> {
    const backend = await this.#backend?.catch(() => null);
    await backend?.close();
  }
}

function render(node: AccessibleNode, depth: number): string {
  const states = node.states.filter((s) => SHOWN_STATES.has(s));
  const text = node.text === undefined ? "" : ` text=${JSON.stringify(node.text.length > CUT_TEXT_AT ? `${node.text.slice(0, CUT_TEXT_AT)}...` : node.text)}`;
  const { x, y, width, height } = node.bounds;
  const line =
    `${"  ".repeat(depth)}- ${node.role} ${JSON.stringify(node.name)} [id=${node.id}]` +
    `${states.length ? ` [${states.join(" ")}]` : ""}${node.actions.length ? ` {${node.actions.join(" ")}}` : ""}${text} @${x},${y} ${width}x${height}`;
  return [line, ...node.children.map((c) => render(c, depth + 1))].join("\n");
}
