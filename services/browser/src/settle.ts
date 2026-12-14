import type { Page } from "playwright-core";

const QUIET_MS = 150;
const MAX_MS = 3_000;

/** Waits for the load event, then until the DOM has been quiet for a moment (bounded). A page that closes or
 * navigates meanwhile has nothing left to wait for. */
export async function settle(page: Page): Promise<void> {
  await page.waitForLoadState("load").catch(() => {});
  await page
    .evaluate(
      ([quiet, max]) =>
        new Promise<void>((resolve) => {
          let timer = setTimeout(done, quiet);
          const stop = setTimeout(done, max);
          const observer = new MutationObserver(() => {
            clearTimeout(timer);
            timer = setTimeout(done, quiet);
          });
          observer.observe(document, { subtree: true, childList: true, attributes: true, characterData: true });
          function done() {
            observer.disconnect();
            clearTimeout(timer);
            clearTimeout(stop);
            resolve();
          }
        }),
      [QUIET_MS, MAX_MS] as const,
    )
    .catch(() => {});
}
