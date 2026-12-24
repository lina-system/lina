// Group 8. A request carries the run's cookies, and the model sees only the status, the final URL, the content type
// and the body. A redirect is followed only within the origin it came from: a token in a redirect target must not
// travel to a site the model never named. A cookie value an endpoint reflects in its body is replaced, so the page
// of a run never hands the session to the model.
import type { APIRequestContext } from "playwright-core";
import { refusal } from "./egress.ts";
import { ToolError } from "./protocol.ts";

export interface HttpResult {
  status: number;
  url: string;
  contentType: string;
  body: string;
}

export const MAX_REDIRECTS = 5;
export const COOKIE_MASK = "[cookie]";
/** Shorter cookie values are not hidden: they would cut ordinary words out of a body. */
const MIN_COOKIE_VALUE = 8;

const REDIRECTS = new Set([301, 302, 303, 307, 308]);

const webUrl = (value: string): URL => {
  const url = new URL(value);
  if (url.protocol !== "http:" && url.protocol !== "https:") throw new ToolError(`refused: ${url.protocol} URLs are not allowed`);
  return url;
};

export async function request(
  context: APIRequestContext,
  cookies: () => Promise<Array<{ value: string }>>,
  options: { url: string; method?: "GET" | "POST" | "PUT" | "PATCH" | "DELETE"; body?: unknown },
): Promise<HttpResult> {
  let url = webUrl(options.url).href;
  let method = options.method ?? "GET";
  let body = options.body;
  for (let hops = 0; ; hops++) {
    const response = await context.fetch(url, { method, data: body, maxRedirects: 0, failOnStatusCode: false }).catch((error: Error) => {
      throw new ToolError(refusal(error.message, method, url) ?? error.message);
    });
    let status: number;
    let headers: Record<string, string>;
    let text: string;
    try {
      status = response.status();
      headers = response.headers();
      text = await response.text();
    } finally {
      await response.dispose();
    }
    const location = headers["location"];
    if (REDIRECTS.has(status) && location) {
      const next = webUrl(new URL(location, url).href);
      if (next.origin !== new URL(url).origin) throw new ToolError(`refused: ${url} redirects to another origin (${next.origin})`);
      if (hops >= MAX_REDIRECTS) throw new ToolError("refused: too many redirects");
      if (status === 303 || ((status === 301 || status === 302) && method === "POST")) {
        method = "GET";
        body = undefined;
      }
      url = next.href;
      continue;
    }
    for (const { value } of await cookies()) if (value.length >= MIN_COOKIE_VALUE) text = text.split(value).join(COOKIE_MASK);
    return { status, url, contentType: headers["content-type"] ?? "", body: text };
  }
}
