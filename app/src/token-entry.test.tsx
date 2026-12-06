import { cleanup, fireEvent, render, waitFor } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "./app";
import { HttpSource } from "./data/http-source";
import { Store } from "./data/store";
import { TOKEN_KEY } from "./data/token";
import { W } from "./words";

afterEach(() => {
  localStorage.removeItem(TOKEN_KEY);
});

test("on first open with no token kept, the app shows one entry screen and nothing else loads", () => {
  localStorage.removeItem(TOKEN_KEY);
  const fetchImpl = vi.fn();
  class FakeSocket {}
  const view = render(<App store={new Store(new HttpSource({ fetch: fetchImpl as typeof fetch, webSocket: FakeSocket as unknown as new (url: string) => WebSocket }))} />);
  expect(view.getByTestId("token-entry")).toBeTruthy();
  expect(view.getByLabelText("앱 토큰").getAttribute("placeholder")).toBe("앱 토큰");
  expect(view.queryByTestId("sidebar")).toBeNull();
  expect(fetchImpl).not.toHaveBeenCalled();
});

test("a token the browser cannot keep leaves the entry screen up", () => {
  localStorage.removeItem(TOKEN_KEY);
  vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
    throw new Error("quota");
  });
  const fetchImpl = vi.fn();
  class FakeSocket {}
  const view = render(<App store={new Store(new HttpSource({ fetch: fetchImpl as typeof fetch, webSocket: FakeSocket as unknown as new (url: string) => WebSocket }))} />);
  fireEvent.input(view.getByLabelText("앱 토큰"), { target: { value: "secret-token" } });
  fireEvent.click(view.getByRole("button", { name: "들어가기" }));
  expect(view.getByRole("alert").textContent).toBe(W.appTokenUnkept);
  expect(view.queryByTestId("sidebar")).toBeNull();
  expect(fetchImpl).not.toHaveBeenCalled();
  expect(localStorage.getItem(TOKEN_KEY)).toBeNull();
  vi.restoreAllMocks();
});

/** Korean, a zero-width space, and curly quotes: none of these can be an HTTP header value. */
const UNSENDABLE = ["한글토큰", "ok\u200b", "ok\u201c"];

test("a token the browser cannot send is refused at entry and the app stays on the token screen", () => {
  localStorage.removeItem(TOKEN_KEY);
  const fetchImpl = vi.fn();
  class FakeSocket {}
  const view = render(<App store={new Store(new HttpSource({ fetch: fetchImpl as typeof fetch, webSocket: FakeSocket as unknown as new (url: string) => WebSocket }))} />);
  for (const token of UNSENDABLE) {
    fireEvent.input(view.getByLabelText("앱 토큰"), { target: { value: token } });
    fireEvent.click(view.getByRole("button", { name: "들어가기" }));
    expect(view.getByRole("alert").textContent).toBe(W.appTokenRefused);
    expect(view.queryByTestId("sidebar")).toBeNull();
    expect(view.queryByText(W.offline)).toBeNull();
    expect(localStorage.getItem(TOKEN_KEY)).toBeNull();
  }
  expect(fetchImpl).not.toHaveBeenCalled();
});

test("a kept token the browser cannot send brings the token screen back and does not stay on 연결 끊김", async () => {
  class FakeSocket {}
  const fetchImpl = vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
    const token = new Headers(init?.headers).get("X-Hermes-Session-Token") ?? "";
    for (let i = 0; i < token.length; i++) {
      if (token.charCodeAt(i) > 0xff) throw new TypeError("String contains non ISO-8859-1 code point");
    }
    return new Response(null, { status: 401 });
  });
  for (const token of UNSENDABLE) {
    cleanup();
    localStorage.setItem(TOKEN_KEY, token);
    const view = render(<App store={new Store(new HttpSource({ fetch: fetchImpl as typeof fetch, webSocket: FakeSocket as unknown as new (url: string) => WebSocket }))} />);
    await waitFor(() => expect(view.getByTestId("token-entry")).toBeTruthy());
    expect(view.getByRole("alert").textContent).toBe(W.appTokenRefused);
    expect(view.queryByText(W.offline)).toBeNull();
  }
});
