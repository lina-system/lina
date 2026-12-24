# Install on the Home Screen

A person can add the web app to a phone or desktop Home Screen. It opens as its own window with the LINA name and icon.

## Platforms

- `web`: shipped.
- `mac`: not planned (the Mac app installs as a native app).
- `iphone`: not planned (the iPhone app installs as a native app).

## Intended behavior

- The page, served under `/app/` like the core serves it, links `/app/manifest.webmanifest`, whose `display` is `standalone`, with the name `LINA` and a start address relative to it (`./`, so the installed app opens `/app/`).
- Every icon the manifest lists, and the Home Screen icon the page links, loads.
- After the first load, a service worker is active for the page.
- The first load after an upgrade shows the new build. A tab that was already open shows `새 버전` with `새로고침` when it returns to the front and each time its live connection opens. On a phone the last row of a list scrolls clear of the offer. It never reloads by itself. `새로고침` keeps the unsent text, destination, quote and attachments of every conversation and goal conversation as they stand when the page leaves, and sends nothing. The page stays as it is and says so while a message or a change is being sent or an attachment is read, while another field holds unsaved text, and when the browser cannot keep the drafts. When no new page has come after 15 seconds, the reload is stopped and the page is usable again with its drafts.
- Kept drafts come back only for the sign-in that wrote them. When another token is stored by then, or none, they are removed unseen.
- Kept drafts leave the device once the new page has drawn them. Ones that a closed tab left behind go after a week, or at once when the device is forgotten.

## Sub-features

- `install-manifest` offers the app for install with its name and display mode.
- `install-icons` gives the Home Screen and the window an icon.
- `install-worker` registers the service worker that installable web apps need.
- `install-update` offers a new build to an open tab and keeps its drafts.

## How to get to it (user POV)

- Safari on iPhone: Share, then `Add to Home Screen`.
- Chrome or Edge on desktop: the install button in the address bar.

## Driving it with verify.mjs

Preconditions:

- `verify.mjs doctor` reports `"healthy": true` for this run.
- The instance serves the production build (`launch` builds one), since the worker registers only in production.

- **Manifest.** Load `/app/?source=synthetic#/`, read the page's `link[rel="manifest"]` and fetch it. Run `node .agents/skills/verify-lina-app/scripts/verify.mjs drive install`. The link is `/app/manifest.webmanifest`; the manifest names `LINA` with `display` `standalone`, and each icon (relative to the manifest) returns `200`.
- **Home Screen icon.** Fetch the page's `link[rel="apple-touch-icon"]`. It returns `200`.
- **Service worker.** Reload the page. `navigator.serviceWorker.getRegistration()` has an `active` worker.
- **Update.** Run `npx playwright test -c web/playwright.config.ts update-offer`. It changes the served page under an open tab with drafts in two goal conversations and in ordinary chat, takes the offer and reads every draft again. It also types and sends while the drafts are being kept, holds the reload over unsaved text, stops a reload that brings no page, and signs another account in from a second window before the new page starts.
- **Proof.** `verify-runs/$VERIFY_RUN_ID/evidence/install/install-1280.json` and `install-390.json` record the manifest name, display, icon count and the worker state.

## Gotchas

- The browser's own install prompt and the iOS Share sheet cannot be driven headless. The driver proves what they read (manifest, icons, worker); the prompt itself needs a person or a device run.
- The worker activates after the first load. Reload before checking it, and wait for `active`, not a fixed delay.
- A dev server (`npm run dev`) registers no worker. Drive only an instance started by `launch`.
- The worker's scope is `/app/`; a worker registered at `/` by an older build is a different registration.

## Not goals

- Push notifications are their own feature ([notifications-push](./notifications-push.md)).
- No offline use: the worker passes every request to the network and caches nothing.
