// Whether a page still shows a vault value it was given, and where a page shows something a screenshot must not. A
// page is read the way the browser holds it, not the way page script sees it: through the DevTools protocol, which
// pierces every shadow root (closed ones included) and every frame, so no part of the page is left out of the scan.
// Anything that cannot be read counts as showing.
import type { BrowserContext, CDPSession, Page } from "playwright-core";
import { type Field, isSensitive, readField } from "./fields.ts";
import type { Secrets } from "./secrets.ts";
import type { Box } from "./visual.ts";

interface DomNode {
  backendNodeId: number;
  nodeType: number;
  nodeName: string;
  nodeValue: string;
  attributes?: string[];
  children?: DomNode[];
  shadowRoots?: DomNode[];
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

/** Every node of a document tree, without the documents of its frames when `frames` is false. A field's own
 * user-agent shadow root only renders its value, which is read from the field itself. */
function* walk(node: DomNode, frames = true): Generator<DomNode> {
  if (node.shadowRootType === "user-agent") return;
  yield node;
  for (const child of [...(node.children ?? []), ...(node.shadowRoots ?? []), ...(frames && node.contentDocument ? [node.contentDocument] : []), ...(node.templateContent ? [node.templateContent] : [])]) {
    yield* walk(child, frames);
  }
}

/** Sessions that together cover every frame: the page's own, and one per frame that runs in another process. A frame
 * that gives none is passed to `unread`. */
async function sessionsOf(page: Page, unread: (error: unknown) => void): Promise<CDPSession[]> {
  const context: BrowserContext = page.context();
  const sessions = [await context.newCDPSession(page)];
  for (const frame of page.frames().slice(1)) {
    try {
      sessions.push(await context.newCDPSession(frame));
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
    await Promise.all(sessions.map((s) => s.detach().catch(() => {})));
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
    for (const session of sessions.slice(1)) {
      const tree = await session.send("Page.getFrameTree").catch(() => null);
      if (tree) byFrame.set(tree.frameTree.frame.id, session);
    }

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
        if (node.contentDocument) {
          await read(session, node.contentDocument, inside);
          continue;
        }
        try {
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

    const typed = docs.flatMap((doc) => [...doc.fields.values()].filter(isSensitive).flatMap((field) => [field.value, field.shown]));
    const all = secrets.withTyped(typed);
    for (const { session, nodes, fields, place } of docs) {
      if (place === null) continue;
      const texts = nodes.filter((node) => node.nodeType === TEXT_NODE);
      // Joined in document order, so a value a page split over adjacent text nodes is found too.
      const found = all.find(texts.map((node) => node.nodeValue).join(""));
      const split = new Set<DomNode>();
      let start = 0;
      for (const node of texts) {
        const end = start + node.nodeValue.length;
        if (found.some(([from, to]) => from < end && to > start)) split.add(node);
        start = end;
      }
      const shows = nodes.filter((node) => {
        const field = fields.get(node);
        if (field && (isSensitive(field) || all.carries(field.value) || all.carries(field.shown))) return true;
        if (node.nodeType === TEXT_NODE) return split.has(node) || all.carries(node.nodeValue);
        return node.attributes?.some((part) => all.carries(part)) ?? false;
      });
      const areas = await Promise.all(shows.map((node) => areasOf(session, node, place)));
      shows.forEach((node, i) => add(node, areas[i]!));
    }
    return { boxes, scroll, secrets: all, unreadFrame, signature: JSON.stringify([scroll, ids, boxes, typed, unreadFrame]) };
  } finally {
    await Promise.all(sessions.map((s) => s.detach().catch(() => {})));
  }
}
