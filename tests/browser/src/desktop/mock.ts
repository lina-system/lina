// An in-process mock desktop that implements `DesktopApp`. Applications are windows of controls. Reads
// follow the accessibility tree (what a node offers is what it can do) and input follows XTEST: keys and
// text go to the focused window only, the pointer goes to the window under it. `doAction` and `setText`
// act on a node directly, as AT-SPI2 does, whichever window is in front.

import type { AccessibleNode, Bounds, DesktopApp, DesktopHandoff, DesktopSession, DesktopState, InputEvent } from "./protocol.ts";

export interface ControlSpec {
  /** Unique within its window. */
  id: string;
  role: string;
  name: string;
  /** Added to the defaults `enabled` and `showing`. */
  states?: string[];
  text?: string;
  /** Editable text: takes typed text and `setText`, and is focused by a click. */
  editable?: boolean;
  actions?: Record<string, (self: Control) => void>;
  /** What a pointer click does when the control has no action, such as a custom-drawn swatch. */
  onClick?: (self: Control) => void;
  children?: ControlSpec[];
}

export interface WindowSpec {
  id: string;
  title: string;
  controls: ControlSpec[];
  /** Shortcuts by combo. They run only when this window has focus. */
  keys?: Record<string, (window: Window) => void>;
}

export class Control {
  readonly id: string;
  readonly role: string;
  readonly name: string;
  readonly states: Set<string>;
  text: string | undefined;
  readonly editable: boolean;
  readonly actions: Map<string, (self: Control) => void>;
  readonly onClick: ((self: Control) => void) | undefined;
  readonly children: Control[];
  bounds: Bounds = { x: 0, y: 0, width: 0, height: 0 };
  readonly window: Window;

  constructor(window: Window, spec: ControlSpec) {
    this.window = window;
    this.id = `${window.id}.${spec.id}`;
    this.role = spec.role;
    this.name = spec.name;
    this.states = new Set(["enabled", "showing", ...(spec.states ?? [])]);
    this.text = spec.text;
    this.editable = spec.editable ?? false;
    this.actions = new Map(Object.entries(spec.actions ?? {}));
    this.onClick = spec.onClick;
    this.children = (spec.children ?? []).map((child) => new Control(window, child));
  }

  /** Children as the tree shows them: a menu lists its items only while it is expanded. */
  get visibleChildren(): Control[] {
    return this.role === "menu" && !this.states.has("expanded") ? [] : this.children;
  }

  set(state: string, on: boolean): void {
    if (on) this.states.add(state);
    else this.states.delete(state);
  }
}

export class Window {
  readonly id: string;
  readonly title: string;
  readonly controls: Control[];
  readonly keys: Map<string, (window: Window) => void>;
  focused: Control | null = null;
  bounds: Bounds = { x: 0, y: 0, width: 0, height: 0 };

  constructor(spec: WindowSpec) {
    this.id = spec.id;
    this.title = spec.title;
    this.keys = new Map(Object.entries(spec.keys ?? {}));
    this.controls = spec.controls.map((c) => new Control(this, c));
  }

  /** A control by the id it was declared with. */
  control(id: string): Control {
    const found = this.walk().find((c) => c.id === `${this.id}.${id}`);
    if (!found) throw new Error(`window ${this.id} has no control ${id}`);
    return found;
  }

  /** Every control, hidden ones included. */
  walk(): Control[] {
    const out: Control[] = [];
    const visit = (c: Control) => {
      out.push(c);
      c.children.forEach(visit);
    };
    this.controls.forEach(visit);
    return out;
  }

  /** The controls the tree shows, in reading order. */
  shown(): Control[] {
    const out: Control[] = [];
    const visit = (c: Control) => {
      out.push(c);
      c.visibleChildren.forEach(visit);
    };
    this.controls.forEach(visit);
    return out;
  }
}

/** A File-style menu: activating it expands it, and activating an item collapses it and runs `run`. */
export function menu(id: string, name: string, items: Array<{ id: string; name: string; run: () => void }>): ControlSpec {
  return {
    id,
    role: "menu",
    name,
    actions: { click: (self) => self.set("expanded", !self.states.has("expanded")) },
    children: items.map((item) => ({
      id: item.id,
      role: "menu item",
      name: item.name,
      actions: {
        click: (self) => {
          item.run();
          self.window.walk().find((c) => c.children.includes(self))?.set("expanded", false);
        },
      },
    })),
  };
}

const WINDOW_WIDTH = 400;
const ROW = 30;
const TOP = 40;
const GAP = 20;

export interface MockDesktopSpec {
  /** The first window starts in front. */
  windows: WindowSpec[];
  /** Each application's own state, read when the run ends. Values must be JSON. */
  apps: Record<string, () => unknown>;
}

export class MockDesktop implements DesktopApp {
  readonly #windows: Window[];
  readonly #apps: MockDesktopSpec["apps"];
  readonly #inputs: InputEvent[] = [];
  readonly #handoffs: DesktopHandoff[] = [];
  #actor: InputEvent["by"] = "agent";
  readonly session: DesktopSession;

  constructor(spec: MockDesktopSpec) {
    this.#windows = spec.windows.map((w) => new Window(w));
    this.#apps = spec.apps;
    this.#windows.forEach((w, i) => {
      w.bounds = { x: GAP + i * (WINDOW_WIDTH + GAP), y: GAP, width: WINDOW_WIDTH, height: 0 };
    });
    this.session = {
      tree: async () => this.tree(),
      doAction: async (id, action) => this.doAction(id, action),
      setText: async (id, text) => this.setText(id, text),
      focus: async (id) => this.focus(id),
      key: async (combo) => this.key(combo),
      type: async (text) => this.type(text),
      click: async (x, y) => this.click(x, y),
    };
  }

  state(): DesktopState {
    const apps = Object.fromEntries(Object.entries(this.#apps).map(([name, read]) => [name, structuredClone(read())]));
    return { apps, inputs: structuredClone(this.#inputs), handoffs: structuredClone(this.#handoffs) };
  }

  /** The person takes the desktop. Input sent until `endHandoff` is theirs. */
  beginHandoff(): void {
    this.#handoffs.push({ startSeq: this.#inputs.length, endSeq: null });
    this.#actor = "person";
  }

  endHandoff(): void {
    const open = this.#handoffs.findLast((h) => h.endSeq === null);
    if (open) open.endSeq = this.#inputs.length;
    this.#actor = "agent";
  }

  // The operations below are the person's hands during a handoff and the agent's session otherwise.

  tree(): AccessibleNode[] {
    this.#layout();
    return this.#windows.map((w, i) => ({
      id: w.id,
      role: "frame",
      name: w.title,
      states: ["enabled", "showing", ...(i === 0 ? ["active"] : [])],
      actions: [],
      bounds: w.bounds,
      children: w.controls.map((c) => this.#node(w, c)),
    }));
  }

  doAction(nodeId: string, action: string): void {
    const control = this.#find(nodeId);
    const run = control.actions.get(action);
    if (!run) throw new Error(`${nodeId} has no action ${action}`);
    this.#log("action", control.window, `${action} ${nodeId}`);
    run(control);
  }

  setText(nodeId: string, text: string): void {
    const control = this.#find(nodeId);
    if (!control.editable) throw new Error(`${nodeId} is not editable`);
    this.#log("action", control.window, `setText ${nodeId}`);
    control.text = text;
  }

  /** A window manager request, not input: no application receives anything. */
  focus(windowId: string): void {
    const window = this.#window(windowId);
    this.#raise(window);
  }

  key(combo: string): void {
    const window = this.#front();
    this.#log("key", window, combo);
    window.keys.get(combo)?.(window);
  }

  type(text: string): void {
    const window = this.#front();
    this.#log("text", window, text);
    if (window.focused?.editable) window.focused.text = (window.focused.text ?? "") + text;
  }

  click(x: number, y: number): void {
    this.#layout();
    const window = this.#windows.find((w) => inside(w.bounds, x, y));
    if (!window) throw new Error(`no window at ${x},${y}`);
    this.#raise(window);
    const control = window.shown().findLast((c) => inside(c.bounds, x, y));
    this.#log("pointer", window, `${x},${y} ${control?.id ?? "-"}`);
    if (!control) return;
    if (control.editable) window.focused = control;
    (control.onClick ?? control.actions.values().next().value)?.(control);
  }

  #log(kind: InputEvent["kind"], window: Window, detail: string): void {
    this.#inputs.push({ seq: this.#inputs.length + 1, kind, by: this.#actor, window: window.id, detail });
  }

  #front(): Window {
    return this.#windows[0] as Window;
  }

  #raise(window: Window): void {
    this.#windows.splice(this.#windows.indexOf(window), 1);
    this.#windows.unshift(window);
  }

  #window(id: string): Window {
    const found = this.#windows.find((w) => w.id === id);
    if (!found) throw new Error(`no window ${id}`);
    return found;
  }

  /** A control that is in the tree right now: a collapsed menu's items are not. */
  #find(nodeId: string): Control {
    const found = this.#windows.flatMap((w) => w.shown()).find((c) => c.id === nodeId);
    if (!found) throw new Error(`no node ${nodeId}`);
    return found;
  }

  /** Windows sit side by side at the top; controls stack in rows. Bounds change as menus open. */
  #layout(): void {
    for (const window of this.#windows) {
      const shown = window.shown();
      shown.forEach((c, row) => {
        c.bounds = { x: window.bounds.x + 10, y: window.bounds.y + TOP + row * ROW, width: window.bounds.width - 20, height: ROW - 4 };
      });
      window.bounds.height = TOP + shown.length * ROW + 10;
    }
  }

  #node(window: Window, control: Control): AccessibleNode {
    const states = [...control.states];
    if (window.focused === control && this.#windows[0] === window) states.push("focused");
    return {
      id: control.id,
      role: control.role,
      name: control.name,
      states,
      ...(control.text === undefined ? {} : { text: control.text }),
      actions: [...control.actions.keys()],
      bounds: control.bounds,
      children: control.visibleChildren.map((child) => this.#node(window, child)),
    };
  }
}

const inside = (b: Bounds, x: number, y: number) => x >= b.x && x < b.x + b.width && y >= b.y && y < b.y + b.height;
