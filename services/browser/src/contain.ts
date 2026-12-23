// Whether a page still shows a vault value it was given, and where a page shows something a screenshot must not. A
// page is read the way the browser holds it, not the way page script sees it: through the DevTools protocol, which
// pierces every shadow root (closed ones included) and every frame, so no part of the page is left out of the scan.
// Anything that cannot be read counts as showing.
import type { BrowserContext, CDPSession, Page } from "playwright-core";
import { type Field, isSensitive, readField } from "./fields.ts";
import { joinedParts, type Secrets } from "./secrets.ts";
import type { Box } from "./visual.ts";

interface DomNode {
  backendNodeId: number;
  nodeType: number;
  nodeName: string;
  nodeValue: string;
  attributes?: string[];
  children?: DomNode[];
  shadowRoots?: DomNode[];
  /** What the styles draw next to the content, such as `::after`. */
  pseudoElements?: DomNode[];
  contentDocument?: DomNode;
  templateContent?: DomNode;
  shadowRootType?: "user-agent" | "open" | "closed";
  /** The frame an element owns. */
  frameId?: string;
}

/** `clean`: no secret anywhere. `shows`: a secret is in the title, a URL, a text, an attribute or a field. */
export type Scan = "clean" | "shows";

const TEXT_NODE = 3;
const FIELDS = new Set(["INPUT", "TEXTAREA"]);
/** Attributes only styles can show, in a box they generate. */
const STYLE_ONLY = new Set(["class", "style", "id"]);
/** How long a page or a frame may take to answer one call: as long as the capture itself may take. */
const ANSWER_MS = 10_000;

/** Every node of a document tree, without the documents of its frames when `frames` is false. A field's own
 * user-agent shadow root only renders its value, which is read from the field itself; that of an SVG `use` holds the
 * copy it draws. */
function* walk(node: DomNode, frames = true): Generator<DomNode> {
  yield node;
  const shadowRoots = (node.shadowRoots ?? []).filter((root) => root.shadowRootType !== "user-agent" || node.nodeName === "use");
  for (const child of [...(node.children ?? []), ...shadowRoots, ...(frames && node.contentDocument ? [node.contentDocument] : []), ...(node.templateContent ? [node.templateContent] : [])]) {
    yield* walk(child, frames);
  }
}

/** The session, with a limit on every call: a page whose script never yields answers none, and the run would wait for it
 * forever. After one call without an answer the others fail at once. */
function limited(session: CDPSession): CDPSession {
  const send = session.send.bind(session) as (method: string, params?: object) => Promise<unknown>;
  let silent = false;
  session.send = (async (method: string, params?: object) => {
    if (silent) throw new Error("the page does not answer");
    let timer: NodeJS.Timeout | undefined;
    const late = new Promise<never>((_, reject) => {
      timer = setTimeout(() => {
        silent = true;
        reject(new Error("the page does not answer"));
      }, ANSWER_MS);
    });
    try {
      return await Promise.race([send(method, params), late]);
    } finally {
      clearTimeout(timer);
    }
  }) as CDPSession["send"];
  return session;
}

/** Lets the sessions go without waiting: a page that does not answer does not answer this either. */
function detach(sessions: CDPSession[]): void {
  for (const session of sessions) session.detach().catch(() => {});
}

/** Sessions that together cover every frame: the page's own, and one per frame that runs in another process. A frame
 * that gives none is passed to `unread`. */
async function sessionsOf(page: Page, unread: (error: unknown) => void): Promise<CDPSession[]> {
  const context: BrowserContext = page.context();
  const sessions = [limited(await context.newCDPSession(page))];
  for (const frame of page.frames().slice(1)) {
    try {
      sessions.push(limited(await context.newCDPSession(frame)));
    } catch (error) {
      // A frame in the page's process has no session of its own: the page's document holds it. Any other failure
      // leaves a frame unread.
      if (!/does not have a separate CDP session/.test(String(error))) unread(error);
    }
  }
  return sessions;
}

async function callOn(session: CDPSession, backendNodeId: number, functionDeclaration: string): Promise<unknown> {
  const { object } = await session.send("DOM.resolveNode", { backendNodeId });
  const { result, exceptionDetails } = await session.send("Runtime.callFunctionOn", { objectId: object.objectId!, functionDeclaration, returnByValue: true });
  if (exceptionDetails) throw new Error("the page failed while it was read");
  return result.value;
}

async function fieldValue(session: CDPSession, backendNodeId: number, clear: boolean): Promise<string> {
  const value = await callOn(
    session,
    backendNodeId,
    clear ? "function () { this.value = ''; this.removeAttribute('value'); return ''; }" : "function () { return String(this.value ?? ''); }",
  );
  return String(value ?? "");
}

async function documentOf(session: CDPSession): Promise<DomNode> {
  return ((await session.send("DOM.getDocument", { depth: -1, pierce: true })) as unknown as { root: DomNode }).root;
}

/** One pass over one session's documents. Returns the fields that hold a secret and whether anything else does. */
async function scanSession(session: CDPSession, secrets: Secrets): Promise<{ fields: number[]; other: boolean }> {
  const root = await documentOf(session);
  const fields: number[] = [];
  const texts: string[] = [];
  let other = false;
  for (const node of walk(root)) {
    if (node.nodeType === TEXT_NODE) texts.push(node.nodeValue);
    if (node.attributes?.some((part) => secrets.carries(part))) other = true;
    if (FIELDS.has(node.nodeName) && secrets.carries(await fieldValue(session, node.backendNodeId, false))) fields.push(node.backendNodeId);
  }
  // Joined in document order, so a value a page split over adjacent text nodes is found too.
  if (secrets.carries(texts.join(""))) other = true;
  return { fields, other };
}

/** Scans every frame of the page. With `clear`, a form field that still holds a secret after a sign-in is emptied
 * first, the way the page would after a full navigation; a secret anywhere else keeps the page `shows`. A page
 * that cannot be read, or that changes while it is read, counts as `shows`. */
export async function scan(page: Page, secrets: Secrets, clear: boolean): Promise<Scan> {
  if (page.frames().some((frame) => secrets.inUrl(frame.url()))) return "shows";
  let sessions: CDPSession[] = [];
  try {
    sessions = await sessionsOf(page, (error) => {
      throw error;
    });
    let shows = false;
    for (const session of sessions) {
      let found = await scanSession(session, secrets);
      if (clear && found.fields.length > 0) {
        for (const id of found.fields) await fieldValue(session, id, true);
        found = await scanSession(session, secrets);
      }
      if (found.other || found.fields.length > 0) shows = true;
    }
    return shows ? "shows" : "clean";
  } catch {
    return "shows";
  } finally {
    detach(sessions);
  }
}

/** What a screenshot of a page must not show, at one moment. */
export interface Sensitive {
  /** The areas to paint, in CSS pixels from the top left of the page. */
  boxes: Box[];
  /** How far the page is scrolled: a point of the viewport is this much further into the page. */
  scroll: { x: number; y: number };
  /** The run's secrets and what the sensitive fields hold, for the text that goes with the image. */
  secrets: Secrets;
  /** A frame could not be read, so what its elements are named is unknown. */
  unreadFrame: boolean;
  /** Equal for two moments only when the set, its areas and the scroll position are the same. */
  signature: string;
}

/** Where a document is in the page: the point its session's coordinates start at, and the box its frame shows it in. */
interface Place {
  x: number;
  y: number;
  clip?: Box;
}

/** One document of the page. `place` is null when the document needs no areas of its own: its frame is painted whole or
 * not shown. */
interface Doc {
  session: CDPSession;
  nodes: DomNode[];
  fields: Map<DomNode, Field>;
  place: Place | null;
}

/** Whether the node shows a document of its own. An object or embed can also show an image, and has no frame then. The
 * root element of a page names its own frame too, so a frame id alone does not tell. */
function ownsFrame(node: DomNode): boolean {
  if (node.contentDocument || ["IFRAME", "FRAME", "FENCEDFRAME"].includes(node.nodeName)) return true;
  return node.frameId !== undefined && ["OBJECT", "EMBED"].includes(node.nodeName);
}

/** Whether what the frame shows is moved, scaled or turned on its way to the page. Runs in the page. */
function isTransformed(this: Element): boolean {
  if (this.currentCSSZoom !== 1) return true;
  for (let el: Element | null = this; el; el = el.assignedSlot ?? el.parentElement ?? (el.getRootNode() as ShadowRoot).host ?? null) {
    const style = getComputedStyle(el);
    if ([style.transform, style.rotate, style.scale, style.translate, style.perspective, style.offsetPath].some((v) => v !== "none")) return true;
  }
  return false;
}

function isField(node: DomNode): boolean {
  if (FIELDS.has(node.nodeName) || node.nodeName === "SELECT") return true;
  const attributes = node.attributes ?? [];
  return attributes.some(
    (name, i) => i % 2 === 0 && ((name === "contenteditable" && attributes[i + 1] !== "false") || (name === "role" && /^(textbox|searchbox|combobox|spinbutton)$/.test(attributes[i + 1]!))),
  );
}

function clipped(box: Box, clip: Box | undefined): Box {
  if (!clip) return box;
  const [x, y] = [Math.max(box.x, clip.x), Math.max(box.y, clip.y)];
  return { x, y, width: Math.min(box.x + box.width, clip.x + clip.width) - x, height: Math.min(box.y + box.height, clip.y + clip.height) - y };
}

/** The areas of the page a node covers: none when it is not rendered. */
async function areasOf(session: CDPSession, node: DomNode, place: Place): Promise<Box[]> {
  const { quads } = await session.send("DOM.getContentQuads", { backendNodeId: node.backendNodeId }).catch((error: Error) => {
    if (/Could not compute content quads/.test(error.message)) return { quads: [] };
    throw error;
  });
  return quads
    .map((q) => {
      const [xs, ys] = [[q[0]!, q[2]!, q[4]!, q[6]!], [q[1]!, q[3]!, q[5]!, q[7]!]];
      const [x, y] = [Math.min(...xs), Math.min(...ys)];
      return clipped({ x: x + place.x, y: y + place.y, width: Math.max(...xs) - x, height: Math.max(...ys) - y }, place.clip);
    })
    .filter((b) => b.width > 0 && b.height > 0);
}

/** Finds everything on the page a screenshot must not show: sensitive fields, whatever repeats one of their values or a
 * secret of the run, and the whole of each frame that is transformed or cannot be read. Fails when the page itself
 * cannot be read. */
export async function collect(page: Page, secrets: Secrets): Promise<Sensitive> {
  // A frame without a session is met again in the walk, as a frame with no document.
  const sessions = await sessionsOf(page, () => {});
  try {
    const main = sessions[0]!;
    const { cssLayoutViewport } = await main.send("Page.getLayoutMetrics");
    const scroll = { x: cssLayoutViewport.pageX, y: cssLayoutViewport.pageY };
    const byFrame = new Map<string, CDPSession>();
    // A frame that does not answer is met again in the walk too. All are asked at once, so many of them cost one wait.
    await Promise.all(
      sessions.slice(1).map(async (session) => {
        const tree = await session.send("Page.getFrameTree").catch(() => null);
        if (tree) byFrame.set(tree.frameTree.frame.id, session);
      }),
    );

    const docs: Doc[] = [];
    const boxes: Box[] = [];
    const ids: number[] = [];
    let unreadFrame = false;
    const add = (node: DomNode, areas: Box[]) => {
      if (areas.length > 0) ids.push(node.backendNodeId);
      boxes.push(...areas);
    };

    const read = async (session: CDPSession, root: DomNode, place: Place | null): Promise<void> => {
      const nodes = [...walk(root, false)];
      const fields = new Map(
        await Promise.all(nodes.filter(isField).map(async (node) => [node, (await callOn(session, node.backendNodeId, readField.toString())) as Field] as const)),
      );
      docs.push({ session, nodes, fields, place });
      for (const node of nodes.filter(ownsFrame)) {
        const areas = place ? await areasOf(session, node, place) : [];
        const whole = areas.length === 0 || ((await callOn(session, node.backendNodeId, isTransformed.toString())) as boolean);
        if (whole) add(node, areas);
        const inside = place && !whole ? { ...place, clip: areas[0]! } : null;
        try {
          if (node.contentDocument) {
            await read(session, node.contentDocument, inside);
            continue;
          }
          const own = byFrame.get(node.frameId ?? "");
          if (!own) throw new Error("the frame gave no session");
          if (inside) {
            // A frame in another process counts its coordinates from its own top left.
            const { model } = await session.send("DOM.getBoxModel", { backendNodeId: node.backendNodeId });
            inside.x += model.content[0]!;
            inside.y += model.content[1]!;
          }
          await read(own, await documentOf(own), inside);
        } catch {
          unreadFrame = true;
          if (!whole) add(node, areas);
        }
      }
    };
    await read(main, await documentOf(main), scroll);

    const sensitive = docs.map((doc) => [...doc.fields.values()].filter(isSensitive));
    const typed = sensitive.flat().flatMap((field) => [field.value, field.shown]);
    const all = secrets.withTyped([...typed, ...sensitive.flatMap((fields) => joinedParts(fields.map((field) => field.value)))]);
    for (const { session, nodes, fields, place } of docs) {
      if (place === null) continue;
      const texts = nodes.filter((node) => node.nodeType === TEXT_NODE);
      // Joined in document order, so a value a page split over adjacent text nodes is found too.
      const split = all.within(texts.map((node) => node.nodeValue), "");
      const shows = new Set([...[...fields].filter(([, field]) => isSensitive(field)).map(([node]) => node), ...texts.filter((_, i) => split.has(i))]);
      const parts = nodes.flatMap((node) => {
        const field = fields.get(node);
        const values = node.nodeType === TEXT_NODE ? [node.nodeValue] : field ? [field.value, field.shown] : [];
        const attributes = (node.attributes ?? []).flatMap((text, i, list) => (i % 2 === 1 ? [{ node, text, styleOnly: STYLE_ONLY.has(list[i - 1]!) }] : []));
        return [...values.map((text) => ({ node, text, styleOnly: false })), ...attributes];
      });
      // Styles can draw an attribute in a box of its own, away from the element, and a variable of `style` in one of any
      // element inside. A short value is often part of a class or a width, so those attributes paint such boxes only.
      const inStyles = new Set<DomNode>();
      // One search for all of them. The character between them is no separator, letter or digit, so each stands alone.
      for (const i of all.within(parts.map((part) => part.text), "\0")) {
        const { node, styleOnly } = parts[i]!;
        if (!styleOnly) shows.add(node);
        else if (!inStyles.has(node)) for (const inside of walk(node, false)) inStyles.add(inside);
      }
      const drawn = [...new Set([...shows, ...[...shows, ...inStyles].flatMap((node) => node.pseudoElements ?? [])])];
      const areas = await Promise.all(drawn.map((node) => areasOf(session, node, place)));
      drawn.forEach((node, i) => add(node, areas[i]!));
    }
    return { boxes, scroll, secrets: all, unreadFrame, signature: JSON.stringify([scroll, ids, boxes, typed, unreadFrame]) };
  } finally {
    detach(sessions);
  }
}
