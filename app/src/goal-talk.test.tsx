import { render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "./app";
import { Store } from "./data/store";
import { SyntheticSource } from "./data/synthetic-source";
import { W } from "./words";

afterEach(() => {
  vi.unstubAllGlobals();
});

// lina-app#337, #430
test("a goal shows its own line and one way to the agent's chat, with no talk box, field or history", async () => {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: true, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", "/app/#/goals/G1");
  const source = new SyntheticSource();
  const goal = source.scene.rows.find((row) => row.id === "G1")!;
  const view = render(<App store={new Store(source)} />);
  const screen = await waitFor(() => view.getByTestId("screen-goal"));
  expect(within(screen).getByTestId("goal-line").textContent).toBe(goal.line);
  expect(within(screen).queryByText(W.ownerWords)).toBeNull();
  await waitFor(() => expect(within(screen).getByTestId("item-chat")).toBeTruthy());
  expect(within(screen).queryByTestId("talk")).toBeNull();
  expect(within(screen).queryByTestId("item-talk-history")).toBeNull();
  expect(within(screen).queryByRole("textbox")).toBeNull();
});

// lina-app#430: a dropped goal is in no list, so its keeper comes from its own record.
test("a dropped goal opened by link names its keeper and the way to that agent's chat", async () => {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: true, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", "/app/#/goals/G1");
  const source = new SyntheticSource();
  const goal = source.scene.rows.find((row) => row.id === "G1")!;
  goal.state = "dropped";
  const view = render(<App store={new Store(source)} />);
  const screen = await waitFor(() => view.getByTestId("screen-goal"));
  const name = source.scene.agents.agents.find((agent) => agent.id === goal.agent)!.name;
  await waitFor(() => expect(within(screen).getByTestId("item-keeper").textContent).toBe(W.kept(name)));
  expect(within(screen).getByTestId("item-chat").textContent).toBe(W.talkTo(name));
});
