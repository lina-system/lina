// Whether a page still shows a vault value it was given, and where a page shows something a screenshot must not. A
// page is read the way the browser holds it: through the DevTools protocol, which pierces every shadow root (closed
// ones included) and every frame, so no part of the page is left out of the scan. Computed styles are read in a world
// of the host's own, where page script has replaced nothing. What a field holds and is called is read in the page's
// world, so a script that replaces what a field answers there is believed. Anything that cannot be read counts as
// showing.
import type { BrowserContext, CDPSession, Frame, Page } from "playwright-core";
import { Deadline } from "./deadline.ts";
import { type Field, isSensitive, readField } from "./fields.ts";
import { decoded, joinedParts, type Secrets } from "./secrets.ts";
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
  pseudoType?: string;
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
/** Attributes that hold names, sizes or geometry. A short value often equals a part of one, so only longer values are looked
 * for in them. What styles draw with them is read from the styles. */
const NOT_TEXT = new Set(
  ("class style id width height viewBox size sizes border cellpadding cellspacing colspan rowspan cols rows maxlength minlength tabindex " +
    "x y x1 y1 x2 y2 cx cy r rx ry dx dy d points transform offset opacity stroke-width stroke-dasharray font-size").split(" "),
);
/** How long the scan of a page after a sign-in may take. */
const SCAN_MS = 10_000;
/** How long one reading for a screenshot may take, and how much of it the frames may take: first to be read, then to find
 * the areas in them, so a slow frame leaves the others their time. The rest is for the page itself, so slow frames are
 * painted whole instead of costing the image. */
const READING_MS = 10_000;
const FRAMES_MS = 5_000;
const AREAS_MS = 2_000;

/** The nodes right inside a node, without the document of a frame when `frames` is false. A field's own user-agent
 * shadow root only renders its value, which is read from the field itself; that of an SVG `use` holds the copy it
 * draws. */
function inside(node: DomNode, frames: boolean): DomNode[] {
  const shadowRoots = (node.shadowRoots ?? []).filter((root) => root.shadowRootType !== "user-agent" || node.nodeName === "use");
  return [...(node.children ?? []), ...shadowRoots, ...(frames && node.contentDocument ? [node.contentDocument] : []), ...(node.templateContent ? [node.templateContent] : [])];
}

/** Every node of a document tree, each before those inside it. */
function* walk(node: DomNode, frames = true): Generator<DomNode> {
  yield node;
  for (const child of inside(node, frames)) yield* walk(child, frames);
}

/** Sends calls to a session until a deadline. */
type Ask = Pick<CDPSession, "send">;

function ask(session: CDPSession, deadline: Deadline): Ask {
  const send = session.send.bind(session) as (method: string, params?: object) => Promise<unknown>;
  return { send: ((method: string, params?: object) => deadline.race(() => send(method, params))) as CDPSession["send"] };
}

/** Lets the sessions go without waiting: a page that does not answer does not answer this either. */
function detach(sessions: CDPSession[]): void {
  for (const session of sessions) session.detach().catch(() => {});
}

/** Sessions that together cover every frame: the page's own, and one per frame that runs in another process. `unread`
 * when a frame gave none. */
async function sessionsOf(page: Page, deadline: Deadline): Promise<{ sessions: CDPSession[]; unread: boolean }> {
  const context: BrowserContext = page.context();
  const open = async (target: Page | Frame) => {
    let made: Promise<CDPSession> | undefined;
    try {
      return await deadline.race(() => (made = context.newCDPSession(target)));
    } catch (error) {
      // One that comes too late has nobody left to use it.
      made?.then((session) => detach([session])).catch(() => {});
      throw error;
    }
  };
  // The browser answers these calls, not the page, so a busy frame delays none of them.
  const sessions = [await open(page)];
  let unread = false;
  for (const frame of page.frames().slice(1)) {
    try {
      sessions.push(await open(frame));
    } catch (error) {
      // A frame in the page's process has no session of its own: the page's document holds it. Any other failure
      // leaves a frame unread.
      if (!/does not have a separate CDP session/.test(String(error))) unread = true;
    }
  }
  return { sessions, unread };
}

/** Calls the function on a node, in the page's world unless another is given. */
async function callOn(session: Ask, backendNodeId: number, functionDeclaration: string, executionContextId?: number, args: unknown[] = []): Promise<unknown> {
  const { object } = await session.send("DOM.resolveNode", { backendNodeId, executionContextId });
  const { result, exceptionDetails } = await session.send("Runtime.callFunctionOn", {
    objectId: object.objectId!,
    functionDeclaration,
    arguments: args.map((value) => ({ value })),
    returnByValue: true,
  });
  if (exceptionDetails) throw new Error("the page failed while it was read");
  return result.value;
}

async function fieldValue(session: Ask, backendNodeId: number, clear: boolean): Promise<string> {
  const value = await callOn(
    session,
    backendNodeId,
    clear ? "function () { this.value = ''; this.removeAttribute('value'); return ''; }" : "function () { return String(this.value ?? ''); }",
  );
  return String(value ?? "");
}

async function documentOf(session: Ask): Promise<DomNode> {
  return ((await session.send("DOM.getDocument", { depth: -1, pierce: true })) as unknown as { root: DomNode }).root;
}

/** One pass over one session's documents. Returns the fields that hold a secret and whether anything else does. */
async function scanSession(session: Ask, secrets: Secrets): Promise<{ fields: number[]; other: boolean }> {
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
  if (secrets.within(texts, "").size > 0) other = true;
  return { fields, other };
}

/** Scans every frame of the page. With `clear`, a form field that still holds a secret after a sign-in is emptied
 * first, the way the page would after a full navigation; a secret anywhere else keeps the page `shows`. A page
 * that cannot be read in time, or that changes while it is read, counts as `shows`. */
export async function scan(page: Page, secrets: Secrets, clear: boolean): Promise<Scan> {
  if (page.frames().some((frame) => secrets.inUrl(frame.url()))) return "shows";
  const deadline = new Deadline(SCAN_MS);
  let sessions: CDPSession[] = [];
  try {
    const opened = await sessionsOf(page, deadline);
    sessions = opened.sessions;
    let shows = opened.unread;
    for (const session of sessions.map((s) => ask(s, deadline))) {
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
    deadline.stop();
    detach(sessions);
  }
}

/** What a screenshot of a page must not show, at one moment. */
export interface Sensitive {
  /** How far the page is scrolled: a point of the viewport is this much further into the page. */
  scroll: { x: number; y: number };
  /** The run's secrets and what the sensitive fields hold, for the text that goes with the image. */
  secrets: Secrets;
  /** The ids of the frames that could not be read in time. What their elements are named is unknown. */
  unread: Set<string>;
  /** What the sensitive fields in each frame hold, by its id. */
  typed: Map<string, string[]>;
  /** The areas to paint when these frames count as unread. */
  view(unread: Set<string>): View;
}

interface View {
  /** In CSS pixels from the top left of the page. */
  boxes: Box[];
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
  ask: Ask;
  nodes: DomNode[];
  fields: Map<DomNode, Field>;
  /** What its sensitive fields hold, also joined over neighbours. */
  typed: string[];
  place: Place | null;
  /** The frame that shows it: none for the page itself. */
  frame: { id: string; owner: Doc; node: DomNode; areas: Box[] } | null;
  /** The frames in it that are painted whole. */
  whole: [DomNode, Box[]][];
  /** The ids of the frames in it whose documents this reading has not. */
  missed: string[];
  /** The host's own world in it, once something is read there. */
  world?: Promise<number>;
}

/** Calls the function on a node of the document where page script has replaced nothing. */
async function callApart(ask: Ask, doc: Doc, node: DomNode, functionDeclaration: string, ...args: unknown[]): Promise<unknown> {
  doc.world ??= (async () => {
    const frameId = doc.frame?.id ?? (await ask.send("Page.getFrameTree")).frameTree.frame.id;
    return (await ask.send("Page.createIsolatedWorld", { frameId, worldName: "lina-screenshot" })).executionContextId;
  })();
  return callOn(ask, node.backendNodeId, functionDeclaration, await doc.world, args);
}

/** The document and those that show it, from the inside out. */
function* around(doc: Doc): Generator<Doc> {
  yield doc;
  if (doc.frame) yield* around(doc.frame.owner);
}

/** Whether the node shows a document of its own. An object or embed can also show an image, and has no frame then. The
 * root element of a page names its own frame too, so a frame id alone does not tell. */
function ownsFrame(node: DomNode): boolean {
  if (node.contentDocument || ["IFRAME", "FRAME", "FENCEDFRAME"].includes(node.nodeName)) return true;
  return node.frameId !== undefined && ["OBJECT", "EMBED"].includes(node.nodeName);
}

/** Whether what the frame shows is moved, scaled or turned on its way to the page. Runs in the host's world. */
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
async function areasOf(session: Ask, node: DomNode, place: Place): Promise<Box[]> {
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

/** The boxes that styles generate for a node, each with its selector. A box can have boxes of its own. */
function* generatedBy(node: DomNode, selector = ""): Generator<[DomNode, string]> {
  for (const box of node.pseudoElements ?? []) {
    const own = `${selector}::${box.pseudoType}`;
    yield [box, own];
    yield* generatedBy(box, own);
  }
}

/** What the styles draw in each of these boxes of the element: its text, images and counters, with attributes and
 * variables filled in. Nothing for a box that draws none, and null for one whose styles the browser does not tell. Runs
 * in the host's world. */
function drawnIn(this: Element, selectors: string[]): (string[] | null)[] {
  const { listStyleType, listStyleImage } = getComputedStyle(this);
  return selectors.map((selector) => {
    const style = getComputedStyle(this, selector);
    if (style.content === "") return null;
    const drawn = [style.content, style.backgroundImage, style.borderImageSource, style.maskImage, ...(selector === "::marker" ? [listStyleType, listStyleImage] : [])];
    if (drawn.every((value) => /^(none|normal|"")$/.test(value))) return [];
    return [...drawn, style.counterReset, style.counterSet, style.counterIncrement];
  });
}

/** A CSS value with the characters its strings and addresses stand for. A page can write a code that is no character, which
 * CSS shows as a replacement character, and an escaped line end stands for nothing. */
const unescaped = (value: string) =>
  value.replace(/\\(?:([0-9a-f]{1,6})(?:\r\n|[ \t\r\n\f])?|\r\n|[\r\n\f]|(.))/gi, (_, code?: string, char = "") => {
    if (code === undefined) return char;
    const point = parseInt(code, 16);
    return point > 0 && point <= 0x10ffff ? String.fromCodePoint(point) : "\ufffd";
  });

/** The variables and counters a `style` sets. A box of any element inside can draw them. */
function handedDown(node: DomNode): string[] {
  return (node.attributes ?? []).flatMap((text, i, all) => (i % 2 === 1 && all[i - 1] === "style" ? text.split(";").filter((part) => /^\s*(--|counter-)/.test(part)) : []));
}

/** What a `style` can draw: its quoted strings and its addresses, which can hold an image. An open end is allowed, as in
 * CSS, so no start is searched twice. */
const DRAWN = /url\((?:\\.|[^)"'\\])*|"(?:\\.|[^"\\])*"?|'(?:\\.|[^'\\])*'?/gis;

/** The texts of a node that can show in its own box. In those of `longOnly` a short value tells nothing. */
function textsOf(node: DomNode, field: Field | undefined): { text: string; longOnly: boolean }[] {
  if (node.nodeType === TEXT_NODE) return [{ text: node.nodeValue, longOnly: false }];
  const texts = [...(field ? [field.value, field.shown] : [])].map((text) => ({ text, longOnly: false }));
  node.attributes?.forEach((text, i, all) => {
    if (i % 2 === 0) return;
    const name = all[i - 1]!;
    texts.push({ text, longOnly: NOT_TEXT.has(name) });
    if (name === "style") for (const drawn of text.match(DRAWN) ?? []) texts.push({ text: unescaped(drawn), longOnly: false });
  });
  return texts;
}

/** Which nodes one of the texts of repeats a secret, as written or percent-encoded. */
function repeating(texts: [DomNode, string][], secrets: Secrets, longOnly = false): DomNode[] {
  const all = texts.flatMap(([node, text]): [DomNode, string][] => (text.includes("%") ? [[node, text], [node, text.replace(/(?:%[0-9a-f]{2})+/gi, (codes) => decoded(codes))]] : [[node, text]]));
  // One search for all of them. The character between them is no separator, letter or digit, so each stands alone.
  return [...secrets.within(all.map(([, text]) => text), "\0", longOnly)].map((i) => all[i]![0]);
}

/** The areas of a document that show a sensitive field or repeat a secret. */
async function shownIn(doc: Doc, ask: Ask, place: Place, secrets: Secrets): Promise<[DomNode, Box[]][]> {
  const { nodes, fields } = doc;
  const texts = nodes.filter((node) => node.nodeType === TEXT_NODE);
  // Joined in document order, so a value a page split over adjacent text nodes is found too.
  const split = secrets.within(texts.map((node) => node.nodeValue), "");
  const parts = nodes.flatMap((node) => textsOf(node, fields.get(node)).map((part) => ({ node, ...part })));
  const pick = (longOnly: boolean) => parts.filter((part) => part.longOnly === longOnly).map(({ node, text }): [DomNode, string] => [node, text]);
  const shows = new Set([
    ...[...fields].filter(([, field]) => isSensitive(field)).map(([node]) => node),
    ...texts.filter((_, i) => split.has(i)),
    ...repeating(pick(false), secrets),
    ...repeating(pick(true), secrets, true),
  ]);
  // Computed styles do not tell everything a box draws, such as the number of a counter. So one that draws something is
  // painted when its element, or one around it, repeats a secret that styles can hand to it.
  const giving = new Set([...shows, ...repeating(nodes.flatMap((node) => handedDown(node).map((text): [DomNode, string] => [node, text])), secrets)]);
  for (const node of nodes) if (giving.has(node)) for (const child of inside(node, false)) giving.add(child);
  // A page asks one call for each element with a generated box, so none when there is nothing to find.
  const styled = secrets.size > 0 ? nodes.filter((node) => node.pseudoElements) : [];
  const drawn = await Promise.all(
    styled.map(async (node) => {
      const boxes = [...generatedBy(node)];
      const texts = (await callApart(ask, doc, node, drawnIn.toString(), boxes.map(([, selector]) => selector))) as (string[] | null)[];
      return boxes.map(([box], i) => ({ box, texts: texts[i]!, given: giving.has(node) }));
    }),
  );
  for (const { box, texts, given } of drawn.flat()) if (!texts || (given && texts.length > 0)) shows.add(box);
  for (const box of repeating(drawn.flat().flatMap(({ box, texts }) => (texts ?? []).map((text): [DomNode, string] => [box, unescaped(text)])), secrets)) shows.add(box);
  return Promise.all([...shows].map(async (node): Promise<[DomNode, Box[]]> => [node, await areasOf(ask, node, place)]));
}

/** Finds everything on the page a screenshot must not show: sensitive fields, whatever repeats one of their values or a
 * secret of the run, and the whole of each frame that is transformed or cannot be read in time. Fails when the page
 * itself cannot be read in time. A frame unread in the `earlier` reading is not tried again, and one unread only now
 * counts as holding what it held then, so a slow frame does not make two readings differ. */
export async function collect(page: Page, secrets: Secrets, outer: Deadline, earlier?: Sensitive): Promise<Sensitive> {
  const deadline = new Deadline(READING_MS, outer);
  const forFrames = new Deadline(FRAMES_MS, deadline);
  let sessions: CDPSession[] = [];
  try {
    // A frame without a session is met again in the walk, as a frame with no document.
    ({ sessions } = await sessionsOf(page, deadline));
    const main = ask(sessions[0]!, deadline);
    const { cssLayoutViewport } = await main.send("Page.getLayoutMetrics");
    const scroll = { x: cssLayoutViewport.pageX, y: cssLayoutViewport.pageY };
    // The target of a frame has the frame's id. The browser answers this too.
    const byFrame = new Map<string, CDPSession>();
    for (const session of sessions.slice(1)) {
      try {
        byFrame.set((await ask(session, deadline).send("Target.getTargetInfo")).targetInfo.targetId, session);
      } catch {
        // The frame closed after its session opened. If the page still has it, the walk meets it without a session.
      }
    }
    const unread = new Set(earlier?.unread);

    const read = async (session: CDPSession, ask: Ask, root: DomNode, place: Place | null, frame: Doc["frame"]): Promise<Doc[]> => {
      const nodes = [...walk(root, false)];
      const fields = new Map(
        await Promise.all(nodes.filter(isField).map(async (node) => [node, (await callOn(ask, node.backendNodeId, readField.toString())) as Field] as const)),
      );
      const sensitive = [...fields.values()].filter(isSensitive);
      const typed = [...sensitive.flatMap((field) => [field.value, field.shown]), ...joinedParts(sensitive.map((field) => field.value))];
      const doc: Doc = { session, ask, nodes, fields, typed, place, frame, whole: [], missed: [] };
      // Side by side: one after another, a slow frame would use up the time of those after it.
      return [doc, ...(await Promise.all(nodes.filter(ownsFrame).map((node) => readFrame(doc, node)))).flat()];
    };
    const readFrame = async (owner: Doc, node: DomNode): Promise<Doc[]> => {
      const { place } = owner;
      const id = node.frameId ?? `node ${node.backendNodeId}`;
      const areas = place ? await areasOf(owner.ask, node, place) : [];
      const whole = areas.length === 0 || unread.has(id) || ((await callApart(owner.ask, owner, node, isTransformed.toString())) as boolean);
      if (whole) owner.whole.push([node, areas]);
      if (unread.has(id)) {
        owner.missed.push(id);
        return [];
      }
      try {
        const within = place && !whole ? { ...place, clip: areas[0]! } : null;
        const session = node.contentDocument ? owner.session : byFrame.get(id);
        if (!session) throw new Error("the frame gave no session");
        if (within && !node.contentDocument) {
          // A frame in another process counts its coordinates from its own top left.
          const { model } = await owner.ask.send("DOM.getBoxModel", { backendNodeId: node.backendNodeId });
          within.x += model.content[0]!;
          within.y += model.content[1]!;
        }
        const own = ask(session, forFrames);
        return await read(session, own, node.contentDocument ?? (await documentOf(own)), within, { id, owner, node, areas });
      } catch {
        unread.add(id);
        owner.missed.push(id);
        if (!whole) owner.whole.push([node, areas]);
        return [];
      }
    };
    const docs = await read(sessions[0]!, main, await documentOf(main), scroll, null);

    // A frame that failed took the documents inside it along, and with them the frames missed there: what it held in the
    // earlier reading has theirs.
    const typedIn = new Map(docs.flatMap((doc) => doc.missed).map((id) => [id, earlier?.typed.get(id) ?? []]));
    const typed = [...docs.flatMap((doc) => doc.typed), ...[...typedIn.values()].flat()].sort();
    for (const doc of docs) if (doc.frame) typedIn.set(doc.frame.id, docs.filter((d) => [...around(d)].includes(doc)).flatMap((d) => d.typed));
    const all = secrets.withTyped(typed);
    const forAreas = new Deadline(AREAS_MS, deadline);
    const shown = await Promise.all(
      docs.map(async (doc) => {
        if (!doc.place) return [];
        try {
          return await shownIn(doc, doc.frame ? ask(doc.session, forAreas) : main, doc.place, all);
        } catch (error) {
          if (!doc.frame) throw error;
          unread.add(doc.frame.id);
          return [];
        }
      }),
    );
    const view = (without: Set<string>): View => {
      const isUnread = ({ frame }: Doc) => frame !== null && without.has(frame.id);
      const painted = new Map(
        docs.flatMap((doc, i): [DomNode, Box[]][] => {
          const [own, ...outside] = [...around(doc)];
          if (outside.some(isUnread)) return [];
          return isUnread(own!) ? [[doc.frame!.node, doc.frame!.areas]] : [...doc.whole, ...shown[i]!];
        }),
      );
      const found = [...painted].filter(([, areas]) => areas.length > 0);
      // Frames are read side by side, so what was found first tells nothing.
      const set = found.map(([node, areas]) => JSON.stringify([node.backendNodeId, areas])).sort();
      return { boxes: found.flatMap(([, areas]) => areas), signature: JSON.stringify([scroll, set, typed]) };
    };
    return { scroll, secrets: all, unread: new Set(unread), typed: typedIn, view };
  } finally {
    // Nothing goes on reading once this returns or fails.
    deadline.stop();
    detach(sessions);
  }
}
