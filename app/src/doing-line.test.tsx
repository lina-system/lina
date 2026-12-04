import { fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "./app";
import { Store } from "./data/store";
import { SyntheticSource } from "./data/synthetic-source";

afterEach(() => {
  vi.unstubAllGlobals();
});

async function chat(agent: string, source = new SyntheticSource()) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: true, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", `/app/#/talk/${agent}`);
  const view = render(<App store={new Store(source)} />);
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  const talk = within(view.getByTestId("agent-talk"));
  await waitFor(() => expect(talk.getByRole("textbox")).toBeTruthy());
  return talk;
}

// lina-app#467
test("an agent that keeps one open goal shows its title and its status above the field, and the line opens it", async () => {
  const talk = await chat("ag-1");
  const line = await waitFor(() => talk.getByTestId("doing-line"));
  expect(line.querySelector(".doing-title")?.textContent).toBe("릴리스 노트 정리");
  expect(line.querySelector(".doing-status")?.textContent).not.toBe("");
  expect(line.querySelector(".doing-more")).toBeNull();
  expect(talk.queryByTestId("pinned-bar")).toBeNull();
  fireEvent.click(line);
  await waitFor(() => expect(window.location.hash).toBe("#/items/G1"));
});

test("of three open goals the line shows the one that waits on the person's decision, and 외 2개", async () => {
  const talk = await chat("ag-3");
  const line = await waitFor(() => talk.getByTestId("doing-line"));
  expect(line.querySelector(".doing-title")?.textContent).toBe("백업 주기 점검");
  expect(line.querySelector(".doing-more")?.textContent).toBe("외 2개");
});

test("of three open goals with no decision waiting the line shows the one that changed last", async () => {
  const source = new SyntheticSource();
  const decision = source.scene.rows.find((row) => row.id === "G3")!;
  if (decision.kind === "goal") decision.goal.waits = [];
  decision.state = "running";
  source.scene.rows.find((row) => row.id === "G3-ask")!.state = "done";
  const talk = await chat("ag-3", source);
  const line = await waitFor(() => talk.getByTestId("doing-line"));
  expect(line.querySelector(".doing-title")?.textContent).toBe("분기 보고서 정리");
  expect(line.querySelector(".doing-more")?.textContent).toBe("외 2개");
});

test("with no turn running and no open goal there is no line", async () => {
  const source = new SyntheticSource();
  source.scene.rows.find((row) => row.id === "G1")!.state = "done";
  const talk = await chat("ag-1", source);
  expect(talk.queryByTestId("doing-line")).toBeNull();
});
