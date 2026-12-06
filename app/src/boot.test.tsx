import { render, waitFor } from "@testing-library/preact";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { ITEMS_PATH, routePath } from "./api/client";
import { Boot } from "./boot";
import { HttpSource } from "./data/http-source";
import { TOKEN_KEY } from "./data/token";

// lina-app#420: when the app throws while drawing after its reads succeeded, it starts once more from the core. The new
// start reads with a new source: an HTTP source keeps ETags, and a store that read with that one would get 304 with no data.

class FakeSocket {
  constructor(readonly url: string) {}
  close() {}
}

/**
 * An agent the core sent without a name. The store keeps it as sent, so the reads succeed; the model throws on it as the
 * screen draws, which is what the boundary catches.
 */
const NAMELESS_AGENT = { id: "agent-a" };

const AGENTS_PATH = routePath("agents");

interface Request {
  readonly url: string;
  readonly ifNoneMatch: string | null;
}

/** A core that tags each list answer with an ETag and answers 304, with no body, to a request that carries it. */
function core() {
  const requests: Request[] = [];
  const fetchImpl = async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    const ifNoneMatch = new Headers(init?.headers).get("If-None-Match");
    requests.push({ url, ifNoneMatch });
    const body = url.split("?")[0] === ITEMS_PATH ? { items: [] } : url === AGENTS_PATH ? { agents: [NAMELESS_AGENT] } : null;
    if (!body) return new Response(null, { status: 404 });
    const etag = `"etag-${url}"`;
    if (ifNoneMatch === etag) return new Response(null, { status: 304 });
    return new Response(JSON.stringify(body), { status: 200, headers: { "Content-Type": "application/json", ETag: etag } });
  };
  return { requests, fetchImpl: fetchImpl as typeof fetch };
}

beforeEach(() => {
  localStorage.setItem(TOKEN_KEY, "token-a");
  window.history.replaceState(null, "", "/app/#/inbox");
});

afterEach(() => {
  localStorage.removeItem(TOKEN_KEY);
  vi.restoreAllMocks();
});

test("an app that throws while drawing starts again on a new source that reads every list in full, and a second error shows its one line", async () => {
  const { requests, fetchImpl } = core();
  // The boundary logs each error it catches; the first one is where the restart begins.
  let restart: number | null = null;
  vi.spyOn(console, "error").mockImplementation(() => {
    restart ??= requests.length;
  });
  const sources = vi.fn(() => new HttpSource({ fetch: fetchImpl, token: () => "token-a", webSocket: FakeSocket as unknown as new (url: string) => WebSocket }));

  const view = render(<Boot source={sources} label={null} />);

  // The restart reads the agents again; it asks for them in full, with no ETag the first start's source kept.
  const afterRestart = () => requests.slice(restart ?? requests.length);
  await waitFor(() => expect(afterRestart().some((request) => request.url === AGENTS_PATH)).toBe(true));
  expect(afterRestart().filter((request) => request.ifNoneMatch !== null)).toEqual([]);
  expect(sources).toHaveBeenCalledTimes(2);

  // The data is still bad: the second start fails too, and the frame says why in one line.
  const frame = await view.findByTestId("draw-failed");
  expect(frame.textContent).toBe("undefined is not iterable (cannot read property Symbol(Symbol.iterator))");
  expect(localStorage.getItem(TOKEN_KEY)).toBe("token-a");
  expect(sources).toHaveBeenCalledTimes(2);
  expect(requests.filter((request) => request.ifNoneMatch !== null)).toEqual([]);
});
