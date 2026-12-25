export function registerServiceWorker(): void {
  if (!import.meta.env.PROD) return;
  if (!("serviceWorker" in navigator)) return;
  window.addEventListener("load", () => {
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
