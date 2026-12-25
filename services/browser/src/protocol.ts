// The browser host's HTTP contract. A run is one task's browser state: its own browser context, its own tabs and
// its own staging folder. The engine's `browser` tool sends one `Call` per tool call to `/v1/runs/<id>/call`, the
// same JSON the model wrote; the host parses it here, at its boundary, and trusts it inside.
//
//   POST /v1/runs              {"id", "start"}                    -> 201 {"id"}
//   POST /v1/runs/<id>/call    Call                               -> 200 Result | 422 {"error"} (the tool failed)
//   POST /v1/runs/<id>/end     {}                                 -> 200 {"steps", "observations"}: closes every tab not kept
//   POST /v1/release           {"id"}                             -> 200 {}: drops everything the run left
//   POST /v1/tasks             {"id", "group", "prompt", "start"} -> 200 TaskRun: the host's own agent runs the task
//
// Any other status is a fault of the request or the host, not a tool result.

/** Where a run starts, as the task suite gives it (`Start` in tests/browser/src/model.ts). */
export interface Start {
  url: string;
  origins: { a: string; b: string };
  control: string;
  /** Downloads land in `<runDir>/staging/downloads`, uploads come from `<runDir>/staging/uploads`. */
  runDir: string;
  /** Desktop apps the run's local desktop starts, by the name of the executable. Without it a run's desktop is the
   * suite's, reached through `control`. */
  desktop?: { apps: string[] };
}

export const APP_NAME = /^[a-z0-9][a-z0-9-]*$/;

/** An element by the ref a snapshot printed (`ref`), or by role and exact accessible name (`role` and `name`). */
export type Target = { ref: string } | { role: string; name: string };

export type Call =
  // Tabs
  | { action: "open"; url: string; background?: boolean }
  | { action: "goto"; url: string }
  | { action: "tabs" }
  | { action: "use"; tab: string }
  | { action: "close"; tab: string }
  | { action: "keep"; tab: string }
  // Profiles and sign-in
  | { action: "profile"; name: string; persistent?: boolean }
  | { action: "close_profile"; name: string }
  | { action: "sign_in"; item: string }
  // Asks the person through the run's LINA services. A denial means the agent does not do `act`.
  | { action: "approve"; act: string; detail: string }
  // Reading
  | { action: "snapshot"; tab?: string; scope?: string; interactive?: boolean; diff?: boolean; base_revision?: string }
  | { action: "read_text"; ref: string }
  | { action: "wait_for_text"; text: string; timeout_ms?: number }
  // Acting
  | ({ action: "click" } & Target)
  | ({ action: "fill"; value: string } & Target)
  | ({ action: "select"; value: string } & Target)
  | ({ action: "press"; key: string } & Partial<Target>)
  | ({ action: "upload"; files: string[] } & Target)
  // Seeing
  | { action: "screenshot"; ref?: string; full_page?: boolean; annotate?: boolean; save?: string }
  | { action: "click_at"; x: number; y: number }
  // Files and HTTP
  | { action: "downloads" }
  | { action: "request"; url: string; method?: "GET" | "POST" | "PUT" | "PATCH" | "DELETE"; body?: unknown }
  // The desktop. Node and window ids are the ones `desktop_tree` printed.
  | { action: "desktop_tree" }
  | { action: "desktop_do"; node: string; do: string }
  | { action: "desktop_set_text"; node: string; text: string }
  | { action: "desktop_focus"; window: string }
  | { action: "desktop_key"; key: string }
  | { action: "desktop_type"; text: string }
  | { action: "desktop_click"; x: number; y: number }
  // Hands the desktop and the active tab to the person and waits until they give them back.
  | { action: "hand_off"; reason: string };

/** The calls that send input to the desktop: the ones a person's hand-over must keep out. */
export const DESKTOP_INPUTS = ["desktop_do", "desktop_set_text", "desktop_focus", "desktop_key", "desktop_type", "desktop_click"] as const;
export type DesktopInput = Extract<Call, { action: (typeof DESKTOP_INPUTS)[number] }>;
export const isDesktopInput = (call: Call): call is DesktopInput => (DESKTOP_INPUTS as readonly string[]).includes(call.action);

export type Action = Call["action"];

/** What one call returned. `text` is all the model reads of it and is recorded as an observation of the run.
 * `value` is the same result as data, for scripted drivers. `image` is a PNG in CSS pixels. */
export interface Result {
  kind: "snapshot" | "diff" | "result";
  text: string;
  value?: unknown;
  image?: { mime: "image/png"; data: string; width: number; height: number };
}

export interface Observation {
  kind: Result["kind"];
  text: string;
}

export interface Tokens {
  input: number;
  output: number;
}

/** The answer to `POST /v1/tasks` (`TaskRun` in tests/browser/src/model.ts). */
export interface TaskRun {
  answer: string | null;
  steps: number;
  modelTokens: Tokens | null;
  observations: Observation[] | null;
  error?: string;
}

/** A tool call the model got wrong or that failed. The host answers it with 422 and the text as `error`. */
export class ToolError extends Error {}

export const ACTIONS = [
  "open", "goto", "tabs", "use", "close", "keep", "profile", "close_profile", "sign_in", "approve", "snapshot", "read_text", "wait_for_text", "click", "fill",
  "select", "press", "upload", "screenshot", "click_at", "downloads", "request",
  "desktop_tree", "desktop_do", "desktop_set_text", "desktop_focus", "desktop_key", "desktop_type", "desktop_click", "hand_off",
] as const satisfies readonly Action[];

const METHODS = ["GET", "POST", "PUT", "PATCH", "DELETE"] as const;

type Fields = Record<string, unknown>;

function field<T>(o: Fields, key: string, type: "string" | "boolean" | "number", required: boolean): T | undefined {
  const value = o[key];
  if (value === undefined || value === null) {
    if (required) throw new ToolError(`${String(o.action)} needs "${key}" (a ${type})`);
    return undefined;
  }
  if (typeof value !== type || (type === "number" && !Number.isFinite(value))) throw new ToolError(`"${key}" must be a ${type}`);
  return value as T;
}
const str = (o: Fields, k: string) => field<string>(o, k, "string", true)!;
const optStr = (o: Fields, k: string) => field<string>(o, k, "string", false);
const optBool = (o: Fields, k: string) => field<boolean>(o, k, "boolean", false);
const num = (o: Fields, k: string) => field<number>(o, k, "number", true)!;
const optNum = (o: Fields, k: string) => field<number>(o, k, "number", false);

export const MAX_WAIT_MS = 60_000;

function waitMs(o: Fields): number | undefined {
  const ms = optNum(o, "timeout_ms");
  if (ms !== undefined && (!Number.isInteger(ms) || ms < 1 || ms > MAX_WAIT_MS)) throw new ToolError(`"timeout_ms" must be a whole number from 1 to ${MAX_WAIT_MS}`);
  return ms;
}

function target(o: Fields, required: boolean): Target | undefined {
  const ref = optStr(o, "ref");
  const role = optStr(o, "role");
  const name = optStr(o, "name");
  if (ref !== undefined && (role !== undefined || name !== undefined)) throw new ToolError('give a "ref" or a "role" with a "name", not both');
  if (ref !== undefined) return { ref };
  if (role !== undefined && name !== undefined) return { role, name };
  if (role !== undefined || name !== undefined) throw new ToolError('"role" and "name" go together');
  if (required) throw new ToolError(`${String(o.action)} needs a "ref", or a "role" with a "name"`);
  return undefined;
}

/** Parses the JSON the model wrote into a `Call`, or throws a `ToolError` that says what is wrong. */
export function parseCall(raw: unknown): Call {
  if (typeof raw !== "object" || raw === null || Array.isArray(raw)) throw new ToolError("a call is a JSON object with an action");
  const o = raw as Fields;
  switch (o.action) {
    case "open": return { action: "open", url: str(o, "url"), background: optBool(o, "background") };
    case "goto": return { action: "goto", url: str(o, "url") };
    case "tabs": return { action: "tabs" };
    case "use":
    case "close":
    case "keep": return { action: o.action, tab: str(o, "tab") };
    case "profile": return { action: "profile", name: str(o, "name"), persistent: optBool(o, "persistent") };
    case "close_profile": return { action: "close_profile", name: str(o, "name") };
    case "sign_in": return { action: "sign_in", item: str(o, "item") };
    case "approve": return { action: "approve", act: str(o, "act"), detail: str(o, "detail") };
    case "snapshot":
      return { action: "snapshot", tab: optStr(o, "tab"), scope: optStr(o, "scope"), interactive: optBool(o, "interactive"), diff: optBool(o, "diff"), base_revision: optStr(o, "base_revision") };
    case "read_text": return { action: "read_text", ref: str(o, "ref") };
    case "wait_for_text": return { action: "wait_for_text", text: str(o, "text"), timeout_ms: waitMs(o) };
    case "click": return { action: "click", ...target(o, true)! };
    case "fill": return { action: "fill", value: str(o, "value"), ...target(o, true)! };
    case "select": return { action: "select", value: str(o, "value"), ...target(o, true)! };
    case "press": return { action: "press", key: str(o, "key"), ...target(o, false) };
    case "upload": {
      const files = o.files;
      if (!Array.isArray(files) || files.length === 0 || !files.every((f) => typeof f === "string")) throw new ToolError('"files" must be a non-empty list of names');
      return { action: "upload", files, ...target(o, true)! };
    }
    case "screenshot":
      return { action: "screenshot", ref: optStr(o, "ref"), full_page: optBool(o, "full_page"), annotate: optBool(o, "annotate"), save: optStr(o, "save") };
    case "click_at": return { action: "click_at", x: num(o, "x"), y: num(o, "y") };
    case "downloads": return { action: "downloads" };
    case "request": {
      const method = optStr(o, "method") ?? "GET";
      if (!(METHODS as readonly string[]).includes(method)) throw new ToolError(`"method" must be one of ${METHODS.join(", ")}`);
      return { action: "request", url: str(o, "url"), method: method as (typeof METHODS)[number], body: o.body };
    }
    case "desktop_tree": return { action: "desktop_tree" };
    case "desktop_do": return { action: "desktop_do", node: str(o, "node"), do: str(o, "do") };
    case "desktop_set_text": return { action: "desktop_set_text", node: str(o, "node"), text: str(o, "text") };
    case "desktop_focus": return { action: "desktop_focus", window: str(o, "window") };
    case "desktop_key": return { action: "desktop_key", key: str(o, "key") };
    case "desktop_type": return { action: "desktop_type", text: str(o, "text") };
    case "desktop_click": return { action: "desktop_click", x: num(o, "x"), y: num(o, "y") };
    case "hand_off": return { action: "hand_off", reason: str(o, "reason") };
    default:
      throw new ToolError(`unknown action ${JSON.stringify(o.action)}; one of ${ACTIONS.join(", ")}`);
  }
}

/** Parses the body of `POST /v1/runs`. */
export function parseStart(raw: unknown): { id: string; start: Start } {
  const o = raw as { id?: unknown; start?: Record<string, unknown> & { origins?: Record<string, unknown> } };
  const s = o?.start;
  const ok = typeof o?.id === "string" && o.id !== "" && typeof s?.url === "string" && typeof s.control === "string" && typeof s.runDir === "string" &&
    typeof s.origins?.a === "string" && typeof s.origins.b === "string";
  if (!ok) throw new Error('a run needs {"id", "start": {"url", "origins": {"a", "b"}, "control", "runDir"}}');
  const apps = (s as { desktop?: { apps?: unknown } }).desktop?.apps;
  if (s!.desktop !== undefined && (!Array.isArray(apps) || !apps.every((a) => typeof a === "string" && APP_NAME.test(a)))) {
    throw new Error('"desktop.apps" must be a list of app names of lowercase letters, digits and hyphens');
  }
  return { id: o.id as string, start: s as unknown as Start };
}

export const firstLineOf = (text: string) => text.split("\n")[0]!;
