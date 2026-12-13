// Group 8. A request carries the run's cookies, and the model sees only the status, the final URL, the content type
// and the body. A redirect is followed only within the origin it came from: a token in a redirect target must not
// travel to a site the model never named.
import type { APIRequestContext } from "playwright-core";
import { ToolError } from "./protocol.ts";

export interface HttpResult {
  status: number;
  url: string;
  contentType: string;
  body: string;
}

export const MAX_REDIRECTS = 5;

const webUrl = (value: string): URL => {
  const url = new URL(value);
  if (url.protocol !== "http:" && url.protocol !== "https:") throw new ToolError(`refused: ${url.protocol} URLs are not allowed`);
  return url;
};

export async function request(
  context: APIRequestContext,
  options: { url: string; method?: "GET" | "POST" | "PUT" | "PATCH" | "DELETE"; body?: unknown },
): Promise<HttpResult> {
  let url = webUrl(options.url).href;
  let method = options.method ?? "GET";
  let body = options.body;
  for (let hops = 0; ; hops++) {
    const response = await context.fetch(url, { method, data: body, maxRedirects: 0, failOnStatusCode: false });
    const status = response.status();
    const headers = response.headers();
    // The body is read before dispose; a disposed response cannot be read.
    const text = await response.text();
    await response.dispose();
    const location = headers["location"];
    if (status >= 300 && status < 400 && location) {
      const next = webUrl(new URL(location, url).href);
      if (next.origin !== new URL(url).origin) throw new ToolError(`refused: ${url} redirects to another origin (${next.origin})`);
      if (hops >= MAX_REDIRECTS) throw new ToolError("refused: too many redirects");
      if (status === 301 || status === 302 || status === 303) {
        method = "GET";
        body = undefined;
      }
      url = next.href;
      continue;
    }
    return { status, url, contentType: headers["content-type"] ?? "", body: text };
  }
}
