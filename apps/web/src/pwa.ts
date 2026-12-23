import { LANGUAGE } from "../../client/src/language";

/** The worker cannot read the choice, and a push may wake it with no page open, so its address carries the language. */
export function registerServiceWorker(): void {
  if (!import.meta.env.PROD) return;
  if (!("serviceWorker" in navigator)) return;
  window.addEventListener("load", () => {
    void navigator.serviceWorker.register(`${import.meta.env.BASE_URL}sw.js?language=${LANGUAGE}`, { scope: import.meta.env.BASE_URL });
  });
}
