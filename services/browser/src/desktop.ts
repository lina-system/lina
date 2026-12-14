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
