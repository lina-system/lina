import { setTimeout as sleep } from "node:timers/promises";
import type { Page, Request, Response } from "playwright-core";

const READS = new Set(["GET", "HEAD", "OPTIONS"]);
/** How long a settled action still waits for the answers to the requests it sent. */
const ANSWER_MS = 2_000;

/** Watches the requests that send data, any method but a read, which a page makes while an action runs. The result
 * of the action names each one with its answer, so the agent learns that a site received a form whose page shows
 * nothing new, instead of loading the page again to look for a sign of it. `redirected` gives the status of a
 * redirect the host followed in the browser's place, whose own request it aborted. The returned function waits a
 * moment for answers still missing, stops watching and gives one line per request, without its address when
 * `hidden`. */
export function watchSent(page: Page, redirected: (request: Request) => number | undefined): (hidden: boolean) => Promise<string[]> {
  const sent: Request[] = [];
  const answers = new Map<Request, string>();
  const onRequest = (request: Request) => {
    if (!READS.has(request.method())) sent.push(request);
  };
  const onResponse = (response: Response) => answers.set(response.request(), String(response.status()));
  const onFailed = (request: Request) => answers.set(request, String(redirected(request) ?? `failed, ${request.failure()?.errorText}`));
  page.on("request", onRequest);
  page.on("response", onResponse);
  page.on("requestfailed", onFailed);
  return async (hidden) => {
    const waiting = sent.filter((request) => !answers.has(request));
    const answered = waiting.map((request) =>
      request.response().then((response) => {
        if (response) answers.set(request, String(response.status()));
      }, () => {}),
    );
    if (waiting.length > 0) await Promise.race([Promise.all(answered), sleep(ANSWER_MS)]);
    page.off("request", onRequest);
    page.off("response", onResponse);
    page.off("requestfailed", onFailed);
    return sent.map((request) => {
      const url = new URL(request.url());
      return `the page sent ${request.method()}${hidden ? "" : ` ${url.origin}${url.pathname}`}: ${answers.get(request) ?? "no answer yet"}`;
    });
  };
}
