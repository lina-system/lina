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

/** A card's row in a screen: its state line, and the kind its icon draws, or null with no icon. */
function row(screen: Element, id: string) {
  const link = screen.querySelector(`[data-testid=row] a[href="#/items/${id}"]`)!;
  return { line: link.querySelector("[data-testid=state]")!.parentElement!.textContent, icon: link.querySelector(".kind")?.getAttribute("data-kind") ?? null };
}

afterEach(() => {
  vi.unstubAllGlobals();
});

// lina-app#355: the status line reads the core's item field. A queued run a machine can take still reads 대기열.
test("a queued run no joined machine can take reads that on its status line, and one a machine can take reads 대기열", async () => {
  const card = await open("#/items/k-109");
  const head = await waitFor(() => card.container.querySelector("article.detail [data-testid=state]"));
  expect(head?.textContent).toBe("머신 없음");
});

// lina-app#337: the core reads a task running as soon as it has any run, even one no machine took.
test("a queued task and its goal never read 진행 중", async () => {
  const goal = await open("#/goals/G10");
  const detail = await waitFor(() => goal.container.querySelector("article.detail")!);
  await waitFor(() => expect(detail.querySelector("[data-testid=row]")).not.toBeNull());
  expect(row(detail, "k-107").line).toBe("대기열");
  const states = [...detail.querySelectorAll("[data-testid=state]")].map((state) => state.textContent);
  expect(states).toContain("대기열");
  expect(detail.textContent).not.toContain("진행 중");
  goal.unmount();
});

// lina-app#411: a goal that waits for a queued task says what the task waits for, never the bare 대기.
test("a goal waiting on a queued run reads 머신 없음 when no machine can take it and 대기열 when one can", async () => {
  for (const [hash, word] of [["#/goals/G11", "머신 없음"], ["#/goals/G10", "대기열"]]) {
    const goal = await open(hash);
    const detail = await waitFor(() => goal.container.querySelector("article.detail")!);
    await waitFor(() => expect(detail.querySelector("[data-testid=row]")).not.toBeNull());
    expect(detail.querySelector("[data-testid=state]")?.textContent).toBe(word);
    expect([...detail.querySelectorAll("[data-testid=state]")].map((state) => state.textContent)).not.toContain("대기");
    goal.unmount();
  }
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
test("a goal waiting on the person says 결정 필요 once in its detail and once in its question", async () => {
  const count = (text: string | null) => (text?.match(/결정 필요|승인 필요/g) ?? []).length;
  const goal = await open("#/goals/G3");
  const detail = await waitFor(() => goal.container.querySelector("article.detail")!);
  await waitFor(() => expect(detail.querySelector("[data-testid=state]")?.textContent).toMatch(/^결정 필요/));
  expect(count(detail.textContent)).toBe(1);
  goal.unmount();

  const card = await open("#/items/G3-ask");
  const page = await waitFor(() => card.container.querySelector("article.detail")!);
  await waitFor(() => expect(page.querySelector("[data-testid=state]")).not.toBeNull());
  expect(page.querySelector("[data-testid=state]")?.textContent).toBe("결정 필요");
  expect(count(page.textContent)).toBe(1);
  card.unmount();
});
