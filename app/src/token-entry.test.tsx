import { render } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "./app";
import { HttpSource } from "./data/http-source";
import { Store } from "./data/store";
import { TOKEN_KEY } from "./data/token";

afterEach(() => {
  localStorage.removeItem(TOKEN_KEY);
});

test("on first open with no token kept, the app shows one entry screen and nothing else loads", () => {
  localStorage.removeItem(TOKEN_KEY);
  const fetchImpl = vi.fn();
  class FakeSocket {}
  const view = render(<App store={new Store(new HttpSource({ fetch: fetchImpl as typeof fetch, webSocket: FakeSocket as unknown as new (url: string) => WebSocket }))} />);
  expect(view.getByTestId("token-entry")).toBeTruthy();
  expect(view.queryByTestId("sidebar")).toBeNull();
  expect(fetchImpl).not.toHaveBeenCalled();
});
