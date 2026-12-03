import { render, waitFor } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "./app";
import { SyntheticSource } from "./data/synthetic-source";
import { Store } from "./data/store";

afterEach(() => {
  vi.unstubAllGlobals();
  document.body.innerHTML = "";
});

test.each([false, true])("talk shows the conversation and no agent card (wide %s)", async (wide) => {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: wide, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", "/app/#/talk/ag-1");
  const view = render(<App store={new Store(new SyntheticSource({ now: Math.floor(Date.now() / 1000) }))} />);
  await waitFor(() => expect(view.getByTestId("agent-talk")).toBeTruthy());
  expect(view.queryByTestId("agent-card")).toBeNull();
  expect(view.container.textContent).not.toContain("에이전트 · 목표");
});
