# Preview of a run's web result

> Architecture: [Services](../ARCHITECTURE.md#services)

A run that builds a web app can serve it while it runs, and the owner opens it from the client at one short-lived address of the core. The owner fetches nothing, and nothing runs on the owner's device. The node carries the requests over calls it makes itself, so the core never connects to a node ([nodes.md](nodes.md)).

## Which runs serve one

Only a run whose task asked for it. The goal session sets `needs.preview: true` on a task of its plan when the person asked to look at the task's web result during the run. The flag is the task's own: a skill or a tool that the task uses never turns it on, and a task that leaves it out, or sets it false, gets no port, no variable, no notice and no path to the core. The poll answer carries `preview: true` only for such a run ([platform-node.yaml](../../contracts/openapi/platform-node.yaml)), so every other run's answer stays as it was.

## How a request travels

1. When `lina-node` starts a run whose task asked for a preview, it picks a free port of `127.0.0.1` that no other run on the node holds. Only when it holds one does it set both `LINA_PREVIEW_PORT` and `LINA_PREVIEW_BASE` (`/preview/<run>/`) in the run's environment and add this one notice to the run's brief: "For this requested preview, you may run one server at 127.0.0.1:$LINA_PREVIEW_PORT under $LINA_PREVIEW_BASE. Serve only this run's web result. Stop the server when the run ends. Start no other background process. All approval rules still apply." Without a port, the run gets none of the three.
2. The node offers the preview only while something listens on that port and every process that listens there belongs to the run's own process group. A port where nothing listens, or one another process took, is not offered.
3. While it offers the preview, the node waits at `POST /api/lina/node/runs/{run}/preview/next` under the run's claim. The core answers `409` for a run whose task did not ask for a preview, so a node cannot open one on its own. The core answers with the next request of the owner's client, or `204` after 20 seconds. An offer whose node has not waited there for 30 seconds closes. A node that is refused asks again after 5 seconds, for as long as the run's tool runs: a renewal that came late gives the run its lease back.
4. The node checks again that the port is the run's, sends the request to `http://127.0.0.1:<port><path>`, and posts the answer to `POST .../preview/answers/{ask}`. It follows no redirect and uses no proxy. When the answer to a `GET` is a `200` HTML page with module scripts (`<script type="module">`) of the run's own server, the node reads the page's module graph from that server and puts it in the page: each module becomes a `data:` URL under a key of one import map, each import of a carried module names its key, and `import.meta.url` keeps naming the module's own address. A module preload of a carried module is dropped, and the page's own import map is merged into that one. A page whose module the server does not answer with `200`, whose module is not read as code, or that would pass 8 MiB with its modules goes as it is. An answer that holds the value of a secret handed to the run, in the page or in one of its modules, does not leave the node: the owner gets `502` instead.
5. The core hands the answer to the waiting request of the owner's client.

## The address

- `GET /api/lina/previews` lists the runs a node offers now. A change of that list appends a `goals`/`preview` event, so the app reloads it.
- `POST /api/lina/runs/{run}/preview` takes the app token or a paired device's token. It answers `{"address", "expires_in"}` with `address` as `/preview/<run>/`, and sets an `HttpOnly`, `Secure`, `SameSite=None` cookie whose path is that address. The cookie is the only secret: the address itself holds none. A new address of the run closes the earlier one, with its cookie. `404 not_offered` when no node offers the run.
- A request under the address is answered only when its cookie matches, the run still runs on the claim that offered it, the node still offers it, the address has time left (`--preview-life`, default `1800` seconds), and the pairing that asked for it was not removed. Any other request gets `404`, whichever check failed. The address alone opens nothing: another device or a new browser has no cookie.
- When the address closes (time runs out, a new address, a removed pairing) or the offer closes (the run ends, the node stops waiting), requests still waiting for an answer end without one.
- The cookie is `Secure`, so the address works over HTTPS or on `localhost`, the way the core is served behind `tailscale serve`.

## What the page can reach

- Every answer carries `Content-Security-Policy: sandbox allow-scripts allow-forms allow-popups allow-modals allow-downloads`, without `allow-same-origin`. The page runs at an opaque origin: it cannot read the app's stored token, and a call it makes to `/api/lina/*` carries no token and is refused.
- Every answer also carries `Referrer-Policy: no-referrer`, `X-Content-Type-Options: nosniff` and `Cache-Control: no-store`. Of the run's own headers only `Accept-Ranges`, `Content-Disposition`, `Content-Language`, `Content-Range`, `Content-Type`, `ETag` and `Last-Modified` pass. A `Location` under the address or a relative one is kept, another one that starts with `/` is put under the address, and one that names another origin is dropped. `Set-Cookie`, `Clear-Site-Data`, `Service-Worker-Allowed` and every other header are dropped.
- Of the owner's request only `Accept`, `Accept-Language`, `Content-Type`, `If-Modified-Since`, `If-None-Match` and `Range` reach the run. Cookies, `Authorization` and `X-Lina-*` headers never do.
- While a node offers the run, the task's card shows a `미리보기` button among the run's actions. The app opens the address in a new tab that cannot reach back to the app.

## Limits

- A request body is at most 1 MiB, an answer at most 8 MiB, and an answer comes within 30 seconds. A WebSocket or a streamed answer does not pass.
- A module script of the run's own server loads inside its page (step 4 above). A request the page makes in CORS mode while it runs does not load: `fetch` and `XMLHttpRequest`, web fonts, workers, and an import whose path is computed at run time. The page's origin is opaque, so the browser sends such a request without the address's cookie, and the core refuses it like any other request without one. Requests the browser makes without CORS, such as the page itself, its styles and its images, carry the cookie and load.
- The run's server gets each request with its whole path, `/preview/<run>/` included, so it serves under `LINA_PREVIEW_BASE`, as the notice says. Links under that base and relative links work. A link from the server's root (`/assets/app.js`) leaves the address and is not found.
- In host-process mode, the run serves on the node's own `127.0.0.1`, in the same environment as the run itself. In Linux container slot mode (#1039), the run serves on `127.0.0.1:$LINA_PREVIEW_PORT` inside its own container network namespace with zero ports published on the host: `lina-node` probes `/proc/net/tcp*` inside the container and relays HTTP requests (including HTML module-graph inlining and secret-leak scanning) into the container's loopback via runtime `exec -i` (`lina-node preview-connect` with shell fallbacks).
- Offers live in the core's memory. After a restart of the core, nodes offer again, and earlier addresses are gone.
