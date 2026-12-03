import { render, waitFor } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "./app";
import { Store } from "./data/store";
import { SyntheticSource } from "./data/synthetic-source";

async function open(hash: string) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: true, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", `/app/${hash}`);
  const view = render(<App store={new Store(new SyntheticSource({ now: Math.floor(Date.now() / 1000) }))} />);
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  return view;
}

function stateOf(screen: Element, id: string): string {
  const link = screen.querySelector(`[data-testid=row] a[href="#/cards/${id}"]`);
  return link?.querySelector("[data-testid=state]")?.textContent ?? "";
}

/** A card's row in a screen: its state line, and the kind its icon draws, or null with no icon. */
function row(screen: Element, id: string) {
  const link = screen.querySelector(`[data-testid=row] a[href="#/cards/${id}"]`)!;
  return { line: link.querySelector("[data-testid=state]")!.parentElement!.textContent, icon: link.querySelector(".kind")?.getAttribute("data-kind") ?? null };
}

afterEach(() => {
  vi.unstubAllGlobals();
});

// lina-app#355: the status line reads the core's item field. A queued run a machine can take still reads 대기열.
test("a queued run no joined machine can take reads that on its status line, and one a machine can take reads 대기열", async () => {
  // #/running is the to-do list (lina-app#349). These tasks sit on the agent's list.
  const list = await open("#/agents/ag-1");
  const screen = list.getByTestId("screen-agent");
  expect(stateOf(screen, "k-109")).toBe("머신 없음");
  expect(stateOf(screen, "k-110")).toBe("대기열");
  list.unmount();

  const card = await open("#/cards/k-109");
  const head = await waitFor(() => card.container.querySelector("article.detail [data-testid=state]"));
  expect(head?.textContent).toBe("머신 없음");
});

// lina-app#337: the core reads a task running as soon as it has any run, even one no machine took.
// #/running is the to-do list (lina-app#349), so these rows are read on the agent's list.
test("the status line is the core's reading: a queued task and its goal never read 진행 중, a checking one reads 검증 중, a running one n분 전 시작, and a code row has no icon", async () => {
  const pesk = await open("#/agents/ag-1");
  const screen = pesk.getByTestId("screen-agent");
  expect(row(screen, "k-108").line).toBe("검증 중 · 25분 전 시작");
  expect(row(screen, "k-101")).toEqual({ line: "진행 중 · 12분 전 시작", icon: null });
  pesk.unmount();

  const mirel = await open("#/agents/ag-2");
  expect(row(mirel.getByTestId("screen-agent"), "k-102").icon).toBe("docs");
  mirel.unmount();

  const goal = await open("#/goals/G10");
  const detail = await waitFor(() => goal.container.querySelector("article.detail")!);
  await waitFor(() => expect(detail.querySelector("[data-testid=row]")).not.toBeNull());
  expect(row(detail, "k-107").line).toBe("대기열");
  const states = [...detail.querySelectorAll("[data-testid=state]")].map((state) => state.textContent);
  expect(states).toContain("대기");
  expect(detail.textContent).not.toContain("진행 중");
  goal.unmount();
});

// What the person has to do reads 결정 필요, never 대기 or 피드백 대기: a goal the core reads waiting on the person's to-do.
// The person's own to-do is no decision (lina-app#386).
test("a goal waiting on the person reads 결정 필요, never 대기", async () => {
  const view = await open("#/goals/G3");
  const head = await waitFor(() => view.container.querySelector("article.detail [data-testid=state]")!);
  expect(head.textContent).toBe("결정 필요");
  expect(view.container.querySelector("article.detail")!.textContent!.replace(/대기열|다른 일 대기/g, "")).not.toContain("대기");
  view.unmount();
});

// lina-app#395: the state word is said once for one item, on its status line, in its card and in its detail.
test("a goal waiting on the person says 결정 필요 once in its detail and once in its card", async () => {
  const count = (text: string | null) => (text?.match(/결정 필요|승인 필요/g) ?? []).length;
  const goal = await open("#/goals/G3");
  const detail = await waitFor(() => goal.container.querySelector("article.detail")!);
  await waitFor(() => expect(detail.querySelector("[data-testid=state]")?.textContent).toMatch(/^결정 필요/));
  expect(count(detail.textContent)).toBe(1);
  goal.unmount();

  const card = await open("#/cards/G3-ask");
  const page = await waitFor(() => card.container.querySelector("article.detail")!);
  await waitFor(() => expect(page.querySelector("[data-testid=decision]")).not.toBeNull());
  expect(page.querySelector("[data-testid=state]")?.textContent).toBe("결정 필요");
  expect(count(page.textContent)).toBe(1);
  card.unmount();
});
