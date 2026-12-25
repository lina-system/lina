import { LANGUAGE } from "../../client/src/language";
import { W } from "../../client/src/words";
import { WORK_ONLY } from "./mode";

/** The build names the page before any language is known, so the work-only name is in Korean until this runs. */
export function nameApp(workOnly: boolean = WORK_ONLY): void {
  const name = workOnly ? W.workOnlyName : "LINA";
  document.title = name;
  document.querySelector("meta[name=apple-mobile-web-app-title]")!.setAttribute("content", name);
}

/** The worker cannot read the choice, and a push may wake it with no page open, so the language is kept in a cache for it.
 *  Its address never names the language: a new address replaces the worker, and a reload that meets that may never be answered. */
export function registerServiceWorker(): void {
  if (!import.meta.env.PROD) return;
  if (!("serviceWorker" in navigator)) return;
  window.addEventListener("load", () => {
    void caches.open("lina-language").then((cache) => cache.put(`${import.meta.env.BASE_URL}language`, new Response(LANGUAGE)))
      .catch((error) => console.error("the language was not kept for notifications", error));
    void navigator.serviceWorker.register(`${import.meta.env.BASE_URL}sw.js`, { scope: import.meta.env.BASE_URL });
  });
}

/** The service worker reads what a push is about with the app's session but cannot read localStorage, so the app keeps it a copy (lina#2146). */
export async function shareSession(token: string | null): Promise<void> {
  if (!("caches" in window)) return;
  try {
    const cache = await caches.open("lina-session"), key = `${import.meta.env.BASE_URL}session`;
    await (token === null ? cache.delete(key) : cache.put(key, new Response(token)));
  } catch (error) { console.warn("push: the session was not shared with the worker", error); }
}
