import { fireEvent, render, waitFor, within } from "@testing-library/preact";
import { expect, test, vi } from "vitest";
import { App } from "./app";
import { SyntheticSource } from "./data/synthetic-source";
import { Store } from "./data/store";

// lina-app#296: a chat pins the to-dos that agent waits on from the person. The bar folds, a row jumps to the item, and an answered to-do leaves without a reload.

const FIRST = "배포를 금요일 오후에 할지 결정 필요";
const SECOND = "공지 문구 확인";
const OTHER = "저장소 접근 권한 주기";

async function open(source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) })) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: true, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", "/app/#/talk/ag-1");
  const view = render(<App store={new Store(source)} />);
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  const talk = view.getByTestId("agent-talk");
  await waitFor(() => expect(within(talk).getByTestId("pinned-bar")).toBeTruthy());
  return { view, source, talk };
}

function scrollBox(element: HTMLElement) {
  element.style.overflowY = "auto";
  let top = 0;
  Object.defineProperty(element, "scrollTop", { configurable: true, get: () => top, set: (value: number) => (top = value) });
  Object.defineProperty(element, "clientHeight", { configurable: true, get: () => 400 });
  element.getBoundingClientRect = () => ({ x: 0, y: 0, top: 0, left: 0, bottom: 400, right: 320, width: 320, height: 400, toJSON() { return {}; } });
  element.scrollTo = (options?: ScrollToOptions | number) => {
    top = typeof options === "number" ? options : (options?.top ?? top);
  };
  return {
    get top() {
      return top;
    },
  };
}

test("a chat whose agent waits on the person for two to-dos shows both, folds, jumps to the card, and drops one when it is answered", async () => {
  const { view, source, talk } = await open();
  const turns = talk.querySelector(".agent-talk-turns") as HTMLElement;
  const bar = within(talk).getByTestId("pinned-bar");
  expect(turns.firstElementChild).toBe(bar);
  const summary = bar.querySelector("summary") as HTMLElement;
  expect(summary.textContent).toContain("할 일 2");
  expect(summary.textContent).toContain(FIRST);
  expect(summary.textContent).not.toContain(OTHER);
  expect(bar.hasAttribute("open")).toBe(false);

  fireEvent.click(summary);
  expect(bar.hasAttribute("open")).toBe(true);
  expect(within(bar).getByRole("button", { name: FIRST })).toBeTruthy();
  expect(within(bar).getByRole("button", { name: SECOND })).toBeTruthy();
  fireEvent.click(summary);
  expect(bar.hasAttribute("open")).toBe(false);

  const card = document.createElement("div");
  card.dataset.itemId = "T2";
  card.textContent = FIRST;
  turns.append(card);
  const scroll = scrollBox(turns);
  card.getBoundingClientRect = () => ({ x: 0, y: 800, top: 800, left: 0, bottom: 840, right: 320, width: 320, height: 40, toJSON() { return {}; } });
  fireEvent.click(summary);
  fireEvent.click(within(bar).getByRole("button", { name: FIRST }));
  expect(scroll.top).toBe(620);
  expect(card.classList.contains("is-jumped")).toBe(true);

  await source.answer("T3", { text: "확인" });
  await waitFor(() => {
    expect(within(talk).getByTestId("pinned-bar").textContent).not.toContain(SECOND);
    expect(within(talk).getByTestId("pinned-bar").textContent).toContain(FIRST);
  }, { timeout: 3000 });
  await source.answer("T2", { option: "금요일 오후" });
  await waitFor(() => expect(view.queryByTestId("pinned-bar")).toBeNull(), { timeout: 3000 });
});
