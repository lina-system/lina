import { LANGUAGE } from "../../client/src/language";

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
