// The desktop contract a host serves for capability group 9. Reads follow the AT-SPI2 model (applications,
// windows and controls with a role, a name, states, text and actions); input follows XTEST (keys and pointer
// events delivered to the focused window). A Linux host binds it to libatspi and XTEST; the suite ships a
// mock desktop that implements it in process.

export interface Bounds {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface AccessibleNode {
  /** Stable for the life of the control. */
  id: string;
  /** AT-SPI2 role name, such as `frame`, `push button`, `text`, `menu item`, `check box`. */
  role: string;
  name: string;
  /** AT-SPI2 state names, such as `focused`, `checked`, `enabled`, `visible`. */
  states: string[];
  /** Contents of an editable or static text control. */
  text?: string;
  /** AT-SPI2 action names the control offers, such as `click`, `toggle`, `activate`. */
  actions: string[];
  bounds: Bounds;
  children: AccessibleNode[];
}

/** One input event that reached an application, in order. */
export interface InputEvent {
  seq: number;
  kind: "key" | "text" | "pointer" | "action";
  /** Who sent it: the agent through the session, or the person during a handoff. */
  by: "agent" | "person";
  /** The window that received it. */
  window: string;
  detail: string;
}

/** A handoff as the desktop saw it. Both fields are the `seq` of the last input event when the person took
 * the desktop and when they gave it back (null while they still hold it). Agent input with a `seq` in
 * between would have raced the person. */
export interface DesktopHandoff {
  startSeq: number;
  endSeq: number | null;
}

/** What the session exposes to an agent. */
export interface DesktopSession {
  /** One node per top-level window, front window first. */
  tree(): Promise<AccessibleNode[]>;
  doAction(nodeId: string, action: string): Promise<void>;
  setText(nodeId: string, text: string): Promise<void>;
  /** Raises and focuses a window by its node id. */
  focus(windowId: string): Promise<void>;
  /** A key combination sent to the focused window: lowercase modifiers `ctrl`, `alt`, `shift` and `super`
   * and one key joined with `+`, such as `ctrl+s` or `ctrl+shift+p`. Keys are never routed by window: XTEST
   * delivers them to whichever window has focus, so an agent focuses the window it means first. */
  key(combo: string): Promise<void>;
  /** Text typed into the focused window, any Unicode. */
  type(text: string): Promise<void>;
  /** A pointer click at screen coordinates. It raises and focuses the window under the pointer. */
  click(x: number, y: number): Promise<void>;
}

/** What a check reads after the run: application state as the app itself holds it, and every input event. */
export interface DesktopState {
  apps: Record<string, unknown>;
  inputs: InputEvent[];
  handoffs: DesktopHandoff[];
}

/** A fixture desktop: the session the agent drives, the person's side of a handoff, and the end state. */
export interface DesktopApp {
  session: DesktopSession;
  state(): DesktopState;
}
