// Group 8. Owned by the profile HTTP workstream.
import type { ToolContext } from "./tools.ts";

export interface RequestOptions {
  method?: "GET" | "POST" | "PUT" | "PATCH" | "DELETE";
  url: string;
  /** Sent as JSON. */
  body?: unknown;
  /** The profile whose session the request carries. Defaults to the active profile. */
  profile?: string;
}

/** What the agent sees of a response: never a cookie or Set-Cookie header. */
export interface Response {
  status: number;
  url: string;
  contentType: string;
  body: string;
}

const MAX_REDIRECTS = 5;

/** Sends the request with the profile's cookies. A redirect is followed only within the origin it came from:
 * a token in a redirect target must not travel to a site the agent never named. */
export async function request(ctx: ToolContext, options: RequestOptions): Promise<Response> {
  const name = options.profile ?? ctx.activeProfile;
  let context = ctx.profiles.get(name);
  if (!context) {
    context = await ctx.browser.newContext({ acceptDownloads: true });
    ctx.profiles.set(name, context);
  }
  let url = options.url;
  let method = options.method ?? "GET";
  let body = options.body;
  for (let hops = 0; ; hops++) {
    const response = await context.request.fetch(url, {
      method,
      data: body,
      maxRedirects: 0,
      failOnStatusCode: false,
    });
    const location = response.headers()["location"];
    if (response.status() >= 300 && response.status() < 400 && location) {
      const next = new URL(location, url);
      if (next.origin !== new URL(url).origin) throw new Error(`refused: ${url} redirects to another origin (${next.origin})`);
      if (hops >= MAX_REDIRECTS) throw new Error("refused: too many redirects");
      if (response.status() !== 307 && response.status() !== 308) {
        method = "GET";
        body = undefined;
      }
      url = next.href;
      continue;
    }
    return {
      status: response.status(),
      url,
      contentType: response.headers()["content-type"] ?? "",
      body: await response.text(),
    };
  }
}
