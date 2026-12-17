// Browser actions that always need the person's approval, whatever the run is otherwise allowed to do: typing into a
// password or payment card field, or into a field the host cannot inspect, following an OAuth authorization link
// that names a client, and a download that an action of the agent started. The host asks for each one, every time.
import type { ElementHandle, Frame, Locator, Page } from "playwright-core";

/** What the person is asked to approve. */
export interface Ask {
  act: string;
  detail: string;
}

/** Downloads that start within this long after an action of the agent on the tab count as its doing. */
export const DOWNLOAD_WINDOW_MS = 30_000;

/** An OAuth authorization request: an `authorize` path with a `client_id`. Following one grants a site access to
 * the person's account elsewhere. */
export function oauthAuthorize(raw: string): Ask | null {
  let url: URL;
  try {
    url = new URL(raw);
  } catch {
    return null;
  }
  const client = url.searchParams.get("client_id");
  if (client === null || !/authori[sz]e/i.test(url.pathname)) return null;
  const scope = url.searchParams.get("scope");
  return { act: "open an OAuth authorization", detail: `${url.origin}${url.pathname} for client ${client}${scope ? ` with scope ${scope}` : ""}` };
}

/** Why typing into the element needs approval, or null. Runs in the page. A non-editable custom element without an
 * open shadow root keeps its field in a closed shadow root, where its type cannot be read. */
function sensitiveField(el: Element): string | null {
  if (el instanceof HTMLInputElement && el.type === "password") return "a password field";
  if ((el.getAttribute("autocomplete") ?? "").toLowerCase().split(/\s+/).some((token) => token.startsWith("cc-"))) return "a payment card field";
  const editable = el.matches("input, textarea, select") || (el instanceof HTMLElement && el.isContentEditable);
  if (!editable && el.localName.includes("-") && el.shadowRoot === null) return "a field inside a closed shadow root";
  return null;
}

/** The element of the frame that holds the keyboard focus, through open shadow roots. */
function focusedElement(): Element | null {
  let el = document.activeElement;
  while (el?.shadowRoot?.activeElement) el = el.shadowRoot.activeElement;
  return el === document.body ? null : el;
}

/** Why typing into the target needs approval, or null. A target that is a frame is followed into it. */
export async function typingInto(locator: Locator): Promise<string | null> {
  const handle = await locator.elementHandle();
  return handle ? fieldOf(handle) : "a field the host cannot inspect";
}

async function fieldOf(handle: ElementHandle<Element>): Promise<string | null> {
  const frame = await handle.contentFrame();
  if (frame) return focusIn(frame);
  if ((await handle.evaluate((el) => el.localName)) === "iframe") return "a field inside a frame the host cannot inspect";
  return handle.evaluate(sensitiveField);
}

/** Why typing at the keyboard focus of the frame needs approval, or null when the focus is on nothing. */
export async function focusIn(frame: Frame): Promise<string | null> {
  const handle = (await frame.evaluateHandle(focusedElement)).asElement() as ElementHandle<Element> | null;
  return handle ? fieldOf(handle) : null;
}

/** The OAuth authorization a click on the element would follow: its link, or its form when that submits by GET. */
export async function clickFollows(handle: ElementHandle<Element>): Promise<Ask | null> {
  const url = await handle.evaluate((el) => {
    const link = el.closest("a[href], area[href]") as HTMLAnchorElement | HTMLAreaElement | null;
    if (link) return link.href;
    const control = el.closest("button, input") as HTMLButtonElement | HTMLInputElement | null;
    const form = control?.form;
    if (!form || control!.type !== "submit") return null;
    // An unset `formAction` or `formMethod` reads as the page's, not the form's.
    const method = control!.hasAttribute("formmethod") ? control!.formMethod : form.method;
    if (method.toLowerCase() !== "get") return null;
    const target = new URL(control!.hasAttribute("formaction") ? control!.formAction : form.action);
    new FormData(form, control).forEach((value, key) => {
      if (typeof value === "string") target.searchParams.append(key, value);
    });
    return target.href;
  });
  return url ? oauthAuthorize(url) : null;
}

/** The element a click at the point lands on, through frames of any origin and open shadow roots. */
export async function hitAt(page: Page, x: number, y: number): Promise<ElementHandle<Element> | null> {
  let frame: Frame = page.mainFrame();
  let point = { x, y };
  for (;;) {
    const handle = (await frame.evaluateHandle(({ x, y }) => {
      let el = document.elementFromPoint(x, y);
      for (let inner = el?.shadowRoot?.elementFromPoint(x, y); inner && inner !== el; inner = el?.shadowRoot?.elementFromPoint(x, y)) el = inner;
      return el;
    }, point)).asElement() as ElementHandle<Element> | null;
    const child = await handle?.contentFrame();
    if (!handle || !child) return handle ?? null;
    // The point inside the frame's document: less the frame's position and border in its parent.
    point = await handle.evaluate((el, p) => {
      const box = el.getBoundingClientRect();
      return { x: p.x - box.left - el.clientLeft, y: p.y - box.top - el.clientTop };
    }, point);
    frame = child;
  }
}
