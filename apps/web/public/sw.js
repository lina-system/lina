// The app's service worker: only bundled font subsets are cached. The core's Web Push messages (lina#244,
// contracts/openapi/platform.yaml PushMessage) show and close notifications. A push says nothing of its item (lina#2146):
// the worker reads that from the core with the app's session. One notification per item: its tag is the push's id, so a
// later message for the same item replaces it, and a `close` message takes it away.

// Copies of PUSH_LINE and PUSH_RECOMMEND of each language's words; src/push-sw.test.tsx holds them equal.
const WORDS = {
  ko: { line: { ask: "결정 필요", reply: "답글", blocked: "중단됨 · 승인 필요", question: "중단됨 · 승인 필요" }, recommend: "추천" },
  en: { line: { ask: "Needs decision", reply: "Reply", blocked: "Stopped · Needs approval", question: "Stopped · Needs approval" }, recommend: "Recommended" },
};
// The app keeps the language it is shown in at this address (src/pwa.ts).
const LANGUAGE_URL = new URL("language", self.registration.scope).href;

async function keptLanguage() {
  try {
    const kept = await caches.match(LANGUAGE_URL), language = kept && (await kept.text());
    if (Object.hasOwn(WORDS, language)) return language;
  } catch (error) {
    console.error("push: the kept language could not be read", error);
  }
  return "ko";
}

// A copy of foldReason in src/model/fold.ts (src/sw.test.ts runs both on the same sentences): a sentence that shows a
// path, a command, a hash, an issue number, an address, a cut-off fragment or an English word is not shown.
const ALLOWED_LATIN = new Set(["LINA", "Honcho", "GitHub", "macOS", "iPhone", "Telegram", "Codex"]);
const FOLD_RULES = [
  /https?:|www\./i,
  /(?<![0-9A-Za-z])(?:[\w.-]+\/[\w.-]+)?#\d+/,
  /\b[0-9a-f]{7,40}\b/,
  /[\w-]\.[A-Za-z][A-Za-z0-9]{0,4}\b|[\w.-]+\/[\w.-]+|(?:^|[\s(])(?:~|\.{1,2})?\/[\w.-]|\\[\w.-]/,
  /`|(?:^|\s)--?[A-Za-z]|(?:^|\s)\$\s|\s(?:\||&&|>>?|<)\s/,
  /(?:…|\.\.\.)\s*$/,
];

// Among Korean words any English one is taken for code. Where English is the language, only its marks and the usual
// commands tell: a command that reads as a plain sentence, a password that is a word, or a name such as SettingsEdits shows.
const LATIN_RULES = [
  // An address: name@host, host:port, an IP address.
  /[\w.-]@\w|\b[A-Za-z][\w.-]*:\d{2,5}\b|\blocalhost\b|\b\d{1,3}(?:\.\d{1,3}){3}\b|::|\b(?:[0-9a-f]{1,4}:){7}/i,
  // A name in code: max_retries, foldReason, KEY=value.
  /\w_\w|\w=\S|\b(?!(?:mac|tv|watch|vision)OS\b)[a-z]{2,}[A-Z]/,
  // A secret under its name: "Password: …", "token = …".
  /\b(?:token|password|passwd|pwd|passcode|passphrase|pin|otp|secret|(?:api|secret|private)[ -]?key|(?:login|one-time|verification) code)\s*[:=]\s*\S|\bbearer\s+(?=\S*\d)\S{8,}/i,
  // A token: a known start, or a long run of mixed letters and digits, or of mixed case.
  /\b(?:sk|pk|rk|glpat|xox[a-z])-\w|\b(?=[A-Za-z]*\d)(?=\d*[A-Za-z])[A-Za-z\d]{16,}\b|(?<![\w-])(?=[\w-]{16})[\w-]*[a-z][A-Z]+[a-z]+[A-Z]/,
  // A command. Those that are also English words need what usually follows them.
  // A title starts with a capital, and Git and Docker with one are names too.
  /\b(?:git|docker|rm|[Ss]udo|[Nn]p[mx]|[Pp]npm|[Kk]ubectl|[Ss]sh|[Ss]cp|[Rr]sync|[Ww]get|[Cc]hmod|[Cc]hown|[Mm]kdir|[Rr]mdir|[Gg]rep|[Ss]ystemctl|[Jj]ournalctl|[Ll]aunchctl|[Pp]sql|[Aa]pt-get|[Pp]ytest|[Vv]itest)\b/,
  /\b(?:Git (?:add|checkout|clone|commit|fetch|merge|pull|push|rebase|reset|revert|stash)|Docker (?:build|compose|exec|pull|push|run))\b/,
  /\b(?:[Cc]argo (?:build|test|run|check|clippy|fmt)|(?:yarn|bun|brew|pip3?|apt) (?:add|install|uninstall|remove|update|upgrade|run|test|build)|(?:Yarn|Bun|Brew|Pip3?|Apt) (?:add|install|uninstall|upgrade))\b/,
];

function readable(text, language) {
  const body = String(text || "").trim();
  if (!body || FOLD_RULES.some((rule) => rule.test(body))) return false;
  if (language !== "ko") return !LATIN_RULES.some((rule) => rule.test(body));
  const latin = (body.match(/[A-Za-z][A-Za-z0-9]*/g) || []).filter((word) => (word.match(/[A-Za-z]/g) || []).length >= 3 && !ALLOWED_LATIN.has(word));
  return latin.length === 0;
}

// Where a notification opens (lina#33): the address the core gave the push (`navigate`, relative to the app's scope),
// or, for a message without one, the card of its item in the chat that holds it, or the list of what waits on the
// person, at its first row, when it has no item. Resolved against the scope, it is the absolute address the device
// opens, with or without this worker: a browser that navigates a notification's `navigate` itself never fires
// `notificationclick`.
function addressOf(message) {
  if (typeof message.navigate === "string" && message.navigate.startsWith("#/")) return message.navigate;
  return message.target ? `#/talk?card=${encodeURIComponent(message.target)}` : "#/todos?at=first";
}

function absolute(address) {
  return new URL(address, self.registration.scope).href;
}

function isDigestTag(tag) {
  return typeof tag === "string" && tag.startsWith("later-digest:");
}

// An approval's title is the core's words for it (`worded`, lina#323): the action and what it is done to, a command
// included, shown as written. Core-formatted digests (`later-digest:`) also keep
// their title and item lines intact so mixed agent names and titles are not dropped. Anything else an agent wrote
// passes the readable filter, as does a question's recommended option, which shows under the line so the question
// can be judged from the lock screen.
function notificationOf(message, language) {
  const line = WORDS[language].line[message.kind] || "";
  const recommend = readable(message.recommend, language) ? `${WORDS[language].recommend} · ${message.recommend}` : "";
  const digest = isDigestTag(message.tag);
  const body = digest ? String(message.body || "").trim() : readable(message.body, language) ? message.body : "";
  const rawTitle = String(message.title || "").trim();
  const options = {
    tag: message.tag,
    body: [line, recommend, body].filter(Boolean).join("\n"),
    lang: language,
    icon: new URL("icons/icon-192.png", self.registration.scope).href,
    timestamp: message.at ? message.at * 1000 : undefined,
    navigate: absolute(addressOf(message)),
  };
  options.data = { kind: message.kind, target: message.target, navigate: options.navigate };
  if (message.interruptionLevel === "passive") {
    options.silent = true;
  }
  return {
    title: (message.worded === true || digest || readable(rawTitle, language)) && rawTitle ? rawTitle : "LINA",
    options,
  };
}

// The app keeps its session here for the worker (src/pwa.ts), which cannot read the page's localStorage.
const SESSION_CACHE = "lina-session";
// A network that never answers must not keep the browser waiting for the notification each push owes.
const READ_LIMIT_MS = 10_000;

// What the core answers at `path` over the app's session, or null when it cannot be read now: offline, signed out,
// revoked, or, for a wake-up, no longer waiting.
async function readCore(path) {
  try {
    const cache = await caches.open(SESSION_CACHE);
    const kept = await cache.match(absolute("session"));
    const token = kept ? await kept.text() : "";
    const response = await fetch(new URL(`/api/lina/${path}`, self.registration.scope), {
      headers: token ? { "X-Lina-Token": token } : {},
      credentials: "same-origin",
      cache: "no-store",
      signal: AbortSignal.timeout(READ_LIMIT_MS),
    });
    // The core refused the session this device holds, so the device was removed: it asks for no more pushes. The app may
    // have kept a new session here since the read began, and that one was not refused.
    if (response.status === 401 && token && (await (await cache.match(absolute("session")))?.text()) === token) {
      await cache.delete(absolute("session"));
      await (await self.registration.pushManager.getSubscription())?.unsubscribe();
    }
    return response.ok ? await response.json() : null;
  } catch (error) {
    console.warn("push: the core was not read", error.name);
    return null;
  }
}

// Reads run side by side, but notifications change in the order the pushes came, so a `close` never overtakes the
// slower read of the `show` before it.
let settled = Promise.resolve();

async function onPush(data) {
  let message = null;
  try {
    message = data ? data.json() : null;
  } catch (error) {
    console.error("push: the message is not JSON", error);
    return;
  }
  if (!message || message.v !== 1 || typeof message.tag !== "string") {
    console.error("push: not a PushMessage", message);
    return;
  }
  const answer = message.wake ? readCore(`push/messages/${encodeURIComponent(message.tag)}`) : countAfter(message);
  const turn = settled.then(() => apply(message, answer));
  settled = turn.catch(() => {});
  await turn;
}

// A close says nothing of the icon's number either, so the worker reads the core's count. A core from before lina#2146
// sent the number in the push.
function countAfter(message) {
  return message.type === "close" && typeof message.badge !== "number" && "setAppBadge" in self.navigator ? readCore("outgoing/badge") : null;
}

async function apply(message, answer) {
  if (message.type === "show") {
    const { title, options } = notificationOf((await answer) || message, await keptLanguage());
    await self.registration.showNotification(title, { ...options, tag: message.tag });
  }
  // close: a tag with nothing open on this device (already dismissed, or never shown here) shows nothing.
  if (message.type === "close") for (const open of await self.registration.getNotifications({ tag: message.tag })) open.close();
  // The icon's number while the app is closed (lina#177); zero takes it off. When it is not known, the number stays
  // until the app opens and reads it.
  const said = await answer, badge = message.badge ?? said?.badge ?? said?.count;
  if (typeof badge === "number" && "setAppBadge" in self.navigator) await self.navigator.setAppBadge(badge).catch((error) => console.warn("push: the app badge was refused", error));
}

// The app's open window goes to the address (focused, so the screen comes forward); with no window open, a new one
// opens at it. An existing query on the scope, such as `source=synthetic`, stays.
async function openItem(notification) {
  const data = (notification && notification.data) || {};
  const navigate = data.navigate || absolute(addressOf(data));
  const hash = new URL(navigate).hash;
  const message = { type: "lina-open", kind: data.kind, target: data.target || "", hash, tag: (notification && notification.tag) || "" };
  const scope = self.registration.scope;
  const windows = (await self.clients.matchAll({ type: "window", includeUncontrolled: true })).filter((client) => client.url.startsWith(scope));
  const app = windows.find((client) => client.focused) || windows[0];
  if (app) {
    app.postMessage(message);
    await app.focus();
    return;
  }
  await self.clients.openWindow(navigate);
}

async function closeMatching(tags, prefixes) {
  for (const open of await self.registration.getNotifications()) {
    if (tags.includes(open.tag) || prefixes.some((prefix) => open.tag.startsWith(prefix))) open.close();
  }
}

self.addEventListener("install", () => {
  self.skipWaiting();
});

self.addEventListener("activate", (event) => {
  event.waitUntil(self.clients.claim());
});

// Keep only the subsets actually used. The rest of the application always goes to the network.
const FONT_CACHE = "lina-pretendard-1.3.9";
const FONT_ROOT = new URL("fonts/pretendard/woff2-dynamic-subset/", self.registration.scope).href;

async function fontSubset(request) {
  const cache = await caches.open(FONT_CACHE).catch(() => null);
  if (!cache) return fetch(request);
  const cached = await cache.match(request);
  if (cached) return cached;
  const response = await fetch(request);
  if (response.ok) await cache.put(request, response.clone()).catch((error) => console.warn("Font cache write failed", error));
  return response;
}

self.addEventListener("fetch", (event) => {
  const { request } = event;
  if (request.method !== "GET") return;
  const bundled = request.url.startsWith(FONT_ROOT) && /^PretendardVariable\.subset\.\d+\.woff2$/.test(request.url.slice(FONT_ROOT.length));
  event.respondWith(bundled ? fontSubset(request) : fetch(request));
});

self.addEventListener("push", (event) => {
  event.waitUntil(onPush(event.data));
});

self.addEventListener("notificationclick", (event) => {
  event.notification.close();
  event.waitUntil(openItem(event.notification));
});

self.addEventListener("message", (event) => {
  const data = event.data;
  if (data && data.type === "lina-close") event.waitUntil(closeMatching(data.tags || [], data.prefixes || []));
});
