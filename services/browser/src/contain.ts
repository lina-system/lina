// Whether a page still shows a vault value it was given. A page is read the way the browser holds it, not the way
// page script sees it: through the DevTools protocol, which pierces every shadow root (closed ones included) and
// every frame, so no part of the page is left out of the scan. Anything that cannot be read counts as showing.
import type { BrowserContext, CDPSession, Page } from "playwright-core";
import type { Secrets } from "./secrets.ts";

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
}

/** `clean`: no secret anywhere. `shows`: a secret is in the title, a URL, a text, an attribute or a field. */
export type Scan = "clean" | "shows";

const TEXT_NODE = 3;
const FIELDS = new Set(["INPUT", "TEXTAREA"]);

/** Every node of a document tree. A field's own user-agent shadow root only renders its value, which is read
 * from the field itself. */
function* walk(node: DomNode): Generator<DomNode> {
  if (node.shadowRootType === "user-agent") return;
  yield node;
  for (const child of [...(node.children ?? []), ...(node.shadowRoots ?? []), ...(node.contentDocument ? [node.contentDocument] : []), ...(node.templateContent ? [node.templateContent] : [])]) {
    yield* walk(child);
  }
}

/** Sessions that together cover every frame: the page's own, and one per frame that runs in another process. */
async function sessionsOf(page: Page): Promise<CDPSession[]> {
  const context: BrowserContext = page.context();
  const sessions = [await context.newCDPSession(page)];
  for (const frame of page.frames().slice(1)) {
    try {
      sessions.push(await context.newCDPSession(frame));
    } catch (error) {
      // A frame in the page's process has no session of its own: the page's document holds it. Any other failure
      // leaves a frame unread, and fails the scan.
      if (!/does not have a separate CDP session/.test(String(error))) throw error;
    }
  }
  return sessions;
}

async function fieldValue(session: CDPSession, backendNodeId: number, clear: boolean): Promise<string> {
  const { object } = await session.send("DOM.resolveNode", { backendNodeId });
  const { result } = await session.send("Runtime.callFunctionOn", {
    objectId: object.objectId!,
    functionDeclaration: clear
      ? "function () { this.value = ''; this.removeAttribute('value'); return ''; }"
      : "function () { return String(this.value ?? ''); }",
    returnByValue: true,
  });
  return String(result.value ?? "");
}

/** One pass over one session's documents. Returns the fields that hold a secret and whether anything else does. */
async function scanSession(session: CDPSession, secrets: Secrets): Promise<{ fields: number[]; other: boolean }> {
  const { root } = (await session.send("DOM.getDocument", { depth: -1, pierce: true })) as unknown as { root: DomNode };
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
    sessions = await sessionsOf(page);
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
