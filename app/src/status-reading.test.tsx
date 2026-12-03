import { render, waitFor } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import type { Run, TaskItem } from "./api/client";
import { App } from "./app";
import { Store } from "./data/store";
import { SyntheticSource } from "./data/synthetic-source";

async function open(hash: string, source: SyntheticSource) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: true, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", `/app/${hash}`);
  const view = render(<App store={new Store(source)} />);
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  return view;
}

/** A task the core reads as running, whose only run is queued. `noMachine` is the item read's field. */
function queued(source: SyntheticSource, id: string, title: string, noMachine: boolean) {
  const sample = source.scene.rows.find((row): row is TaskItem => row.kind === "task" && row.id === "k-101");
  if (!sample) throw new Error("k-101");
  const base = sample.task.runs[0];
  const run: Run = { ...base, attempt: 1, state: "queued", no_machine: noMachine, cause: "", machine: null, artifacts: [], pull_request: null };
  source.scene.rows.push({ ...sample, id, title, state: "running", line: "", detail: [], goal_id: null, task: { n: 1, done_when: "합계가 있음", after: [], runs: [run] } });
}

function stateOf(screen: Element, id: string): string {
  const link = screen.querySelector(`[data-testid=row] a[href="#/cards/${id}"]`);
  return link?.querySelector("[data-testid=state]")?.textContent ?? "";
}

afterEach(() => {
  vi.unstubAllGlobals();
});

// lina-app#355: the status line reads the core's item field. A queued run a machine can take still reads 대기열.
test("a queued run no joined machine can take reads that on its status line, and one a machine can take reads 대기열", async () => {
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
  queued(source, "k-109", "월별 합계 만들기", true);
  queued(source, "k-110", "지난달 합계 맞추기", false);
  const view = await open("#/running", source);
  const screen = view.getByTestId("screen-running");
  expect(stateOf(screen, "k-109")).toBe("기기 없음");
  expect(stateOf(screen, "k-110")).toBe("대기열");
});
