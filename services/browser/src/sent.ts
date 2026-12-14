import { setTimeout as sleep } from "node:timers/promises";
import type { Page, Request, Response } from "playwright-core";

const READS = new Set(["GET", "HEAD", "OPTIONS"]);
/** How long a settled action still waits for the answers to the requests it sent. */
const ANSWER_MS = 2_000;

/** Watches the requests that send data, any method but a read, which a page makes while an action runs. The result
 * of the action names each one with its answer, so the agent learns that a site received a form whose page shows
 * nothing new, instead of loading the page again to look for a sign of it. A redirect names where it leads, such as
 * a sign-in page when the session ended. `redirected` gives a redirect the host followed in the browser's place, whose
 * own request it aborted. The returned function waits a moment for answers still missing, stops watching and gives
 * one line per request, without addresses when `hidden`. */
export function watchSent(page: Page, redirected: (request: Request) => Redirect | undefined): (hidden: boolean) => Promise<string[]> {
  const sent: Request[] = [];
  const answers = new Map<Request, Answer>();
  const onRequest = (request: Request) => {
    if (!READS.has(request.method())) sent.push(request);
  };
  const onResponse = (response: Response) => answers.set(response.request(), answerOf(response));
  const onFailed = (request: Request) => answers.set(request, redirected(request) ?? `failed, ${request.failure()?.errorText}`);
  page.on("request", onRequest);
  page.on("response", onResponse);
  page.on("requestfailed", onFailed);
  return async (hidden) => {
    const waiting = sent.filter((request) => !answers.has(request));
    const answered = waiting.map((request) =>
      request.response().then((response) => {
        if (response) answers.set(request, answerOf(response));
      }, () => {}),
    );
    if (waiting.length > 0) await Promise.race([Promise.all(answered), sleep(ANSWER_MS)]);
    page.off("request", onRequest);
    page.off("response", onResponse);
    page.off("requestfailed", onFailed);
    return sent.map((request) => {
      const answer = answers.get(request) ?? "no answer yet";
      const text = typeof answer === "string" ? answer : `${answer.status}${answer.to && !hidden ? ` to ${address(answer.to)}` : ""}`;
      return `the page sent ${request.method()}${hidden ? "" : ` ${address(request.url())}`}: ${text}`;
    });
  };
}

/** A redirect by its status and the absolute address it leads to. */
export interface Redirect {
  status: number;
  to?: string;
}
type Answer = Redirect | string;

function answerOf(response: Response): Redirect {
  const status = response.status();
  const location = status >= 300 && status < 400 ? response.headers()["location"] : undefined;
  return { status, to: location === undefined ? undefined : (URL.parse(location, response.url())?.href ?? undefined) };
}

/** An address without its query and fragment, which can carry tokens. */
function address(url: string): string {
  const parsed = new URL(url);
  return `${parsed.origin}${parsed.pathname}`;
}
