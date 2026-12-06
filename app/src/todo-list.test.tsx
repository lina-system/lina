import { fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "./app";
import { routesFor } from "./data/live";
import { nowSeconds } from "./data/source";
import { SyntheticSource } from "./data/synthetic-source";
import { Store } from "./data/store";
import type { StoredCopy, StoredSnapshot } from "./data/stored";
import { REPORT_IDS } from "./fixtures/reports";
import { buildModel } from "./model";
import { STATE_WORD, W } from "./words";

function setWide(wide: boolean) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: wide, media: query, addEventListener() {}, removeEventListener() {} }));
}

async function open(hash: string, source: SyntheticSource, wide = true) {
  setWide(wide);
  window.history.replaceState(null, "", `/app/${hash}`);
  const view = render(<App store={new Store(source)} />);
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  return view;
}

afterEach(() => {
  vi.useRealTimers();
});

// lina-app#295: a run's `at` is its last state change, not its start, so the contract never says how long a finished
// task took. Its page says when it ended and no time taken (k-105 ran 9 minutes by its run's `at` alone).
test.each(["#/home", "#/todos"])("%s shows the to-do list, and a goal opened from it stays beside that list", async (hash) => {
  const view = await open(hash, new SyntheticSource());
  expect(view.queryByTestId("screen-running")).toBeNull();
  const list = view.getByTestId("screen-todos");
  fireEvent.click(within(list).getAllByTestId("goal-row")[0].querySelector("button")!);
  await waitFor(() => expect(view.getByTestId("todo-panel")).toBeTruthy());
  expect(view.getByTestId("screen-todos")).toBeTruthy();
  expect(view.queryByTestId("screen-running")).toBeNull();
});

test("a finished task's page says when it ended and no time taken", async () => {
  const view = await open("#/items/k-105", new SyntheticSource());
  const card = await waitFor(() => view.getByTestId("screen-item"));
  const state = within(card).getAllByTestId("state")[0];
  expect(state.textContent).toBe(STATE_WORD.done);
  expect(state.parentElement?.textContent).not.toContain("소요");
});

// lina-app#295: #284 left the finished rows at one page of 50, so older history was missing and its count looked complete.
// The contract pages them by `limit` alone: a full page offers one more, and a work change reads again as far as was read.
test("the finished rows are read page by page, and a change keeps every page read", async () => {
  const store = new Store(new SyntheticSource({ manyFinished: true }));
  await store.refresh();
  const page = () => store.final()?.items.length ?? 0;
  const finished = () => buildModel(store.input(), nowSeconds()).todoList.finished;
  expect(page()).toBe(50);
  expect(finished().more).toBe(true);
  expect(finished().rows.some((row) => row.item.kind !== "todo")).toBe(false);
  expect(await store.readMoreFinal()).toBe(true);
  expect(page()).toBeGreaterThan(50);
  expect(finished().more).toBe(false);
  const shown = finished().rows.length;
  await store.invalidate(routesFor([{ source: "work", kind: "answered", id: "T2", at: 1 }], store));
  expect(finished().rows).toHaveLength(shown);
  expect(page()).toBeGreaterThan(50);
});

// lina-app#295: the to-do entry was a placeholder. It opens one list for everything: the quick-add row, the person's
// to-dos by when, then the agents' open goals under each agent's heading. A Wednesday: this week has days after today.
test("the to-do entry opens one list: a quick-add row, the person's to-dos under today, this week and later, and the agents' goals under each agent", async () => {
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(new Date(2026, 11, 2, 12));
  const view = await open("#/todos", new SyntheticSource({ todoList: true }));
  const list = view.getByTestId("screen-todos");
  expect(within(list).getByTestId("todo-quick-add").querySelector("input[type=text]")).not.toBeNull();
  expect([...list.querySelectorAll("[data-testid^=todo-group-]")].map((group) => group.getAttribute("data-testid"))).toEqual(["todo-group-today", "todo-group-week", "todo-group-later"]);
  const ids = (group: string) => [...within(list).getByTestId(group).querySelectorAll("[data-testid=todo-row]")].map((row) => row.getAttribute("data-id"));
  // With no date, the to-dos an agent waits on (a goal's, a task's, a question) stand under today; the person's own
  // stand under later, after the dated ones.
  expect(ids("todo-group-today")).toEqual(["T14", "T2", "G3-ask", "T12", "k-102-ask"]);
  expect(ids("todo-group-week")).toEqual(["T3"]);
  expect(ids("todo-group-later")).toEqual(["T9", "T15"]);
  const agents = within(list)
    .getAllByTestId("todo-agent")
    .map((section) => [section.getAttribute("data-agent"), [...section.querySelectorAll("[data-testid=goal-row]")].map((row) => row.getAttribute("data-id"))]);
  expect(agents).toEqual([
    ["ag-1", ["G1"]],
    ["ag-2", ["G2", "G5", "G12"]],
    ["ag-3", ["G3", "G10", "G11", "G6"]],
  ]);
});

// lina-app#306: a task's detail in the panel is its card page, whose reports stand as cards; the panel read only the task's
// record, so a task opened there first showed none. k-101 is finished here and holds the long report.
test("a finished task opened in the to-do list's panel shows the report that belongs to it", async () => {
  const view = await open("#/todos?detail=k-101", new SyntheticSource({ delegatedTodos: true, reports: true }));
  const panel = await waitFor(() => view.getByTestId("todo-panel"));
  await waitFor(() => expect(within(panel).getByTestId("screen-item")).not.toBeNull());
  expect(within(panel).getAllByTestId("state")[0].textContent).toBe(STATE_WORD.done);
  const box = await waitFor(() => within(panel).getByTestId("card-reports"));
  await waitFor(() => expect(within(box).getByTestId("report-card").getAttribute("data-report")).toBe(REPORT_IDS.long));
});

// lina-app#306: a page more of the finished rows replaces the first page, which the chat's cards read alone, so a finished
// item's card (the done goal G9 of the cards scene) went from the chat, and could not come back.
test("a finished item's card stays in the chat after the finished rows read a page more", async () => {
  const view = await open("#/todos?chat=ag-1", new SyntheticSource({ cards: true, manyFinished: true }));
  const panel = await waitFor(() => view.getByTestId("todo-panel"));
  await waitFor(() => expect(panel.querySelector("[data-testid=item-card][data-item=G9]")).not.toBeNull());
  (await waitFor(() => view.getByTestId("todo-finished-toggle"))).click();
  (await waitFor(() => within(view.getByTestId("todo-finished")).getByText("더 보기"))).click();
  await waitFor(() => expect(view.queryByText("더 보기")).toBeNull());
  await waitFor(() => expect(panel.querySelector("[data-testid=item-card][data-item=G9]")).not.toBeNull());
});

// lina-app#345: a goal's question is answered at its card in its keeper's chat, so its row opens that chat there.
// T2 is G1's question with two options.
test.each([
  ["1280", true],
  ["390", false],
] as const)("at %s a goal question's row opens its keeper's chat at its card, with its options", async (_width, wide) => {
  const view = await open("#/todos", new SyntheticSource({ todoList: true }), wide);
  const row = await waitFor(() => view.getAllByTestId("todo-row").find((each) => each.dataset.id === "T2")!);
  fireEvent.click(row.querySelector(".row-button")!);
  await waitFor(() => expect(window.location.hash).toMatch(/^#\/todos\?chat=ag-\d&card=T2$/));
  const card = await waitFor(() => view.container.querySelector<HTMLElement>("[data-testid=item-card][data-item=T2]")!);
  await waitFor(() => expect(card.classList.contains("is-marked")).toBe(true));
  expect([...card.querySelectorAll(".item-card-tile")].map((tile) => tile.textContent)).toEqual(["금요일 오후", "월요일 오전"]);
});

// lina-app#306: a refused tick drops its tick; the row says why beside the to-do's box, as the to-do's card in a chat does.
test("a to-do's row says why its tick was refused", async () => {
  const source = new SyntheticSource({ todoList: true });
  vi.spyOn(source, "answer").mockResolvedValue({ ok: false, status: 409, detail: "refused" });
  const view = await open("#/todos", source);
  const row = await waitFor(() => view.getAllByTestId("todo-row").find((each) => each.querySelector(".item-card-mark.is-checkbox"))!);
  (row.querySelector(".item-card-mark.is-checkbox") as HTMLButtonElement).click();
  await waitFor(() => expect(within(row).getByTestId("write-error").textContent).not.toBe(""), { timeout: 5000 });
  expect(row.querySelector(".item-card-mark.is-checkbox")?.getAttribute("aria-pressed")).toBe("false");
}, 10000);

test("a line with no @ is kept by the agent the settings name, and @name sends that agent without leaving the mention", async () => {
  class Recording extends SyntheticSource {
    readonly bodies: Parameters<SyntheticSource["addItem"]>[0][] = [];
    override async addItem(body: Parameters<SyntheticSource["addItem"]>[0]) {
      this.bodies.push(body);
      return super.addItem(body);
    }
  }
  const source = new Recording({ todoList: true });
  const second = source.scene.agents.agents[1];
  Object.assign(source.scene.settings, { linaAgent: second.id });
  const view = await open("#/todos", source);
  const form = () => view.getByTestId("todo-quick-add");
  const type = (text: string) => {
    const field = within(form()).getByRole("textbox", { name: "할 일" }) as HTMLInputElement;
    field.value = text;
    fireEvent.input(field);
  };
  const save = () => fireEvent.click(within(form()).getByRole("button", { name: "저장" }));
  const rowOf = (title: string) => view.getAllByTestId("todo-row").find((each) => each.querySelector(".title")?.textContent === title);

  type("우유 사기");
  save();
  const plain = await waitFor(() => {
    const row = rowOf("우유 사기");
    if (!row) throw new Error("missing row");
    return row;
  });
  expect(source.bodies[0]).toEqual({ text: "우유 사기", due: null });
  expect(source.bodies[0]).not.toHaveProperty("agent");
  fireEvent.click(plain.querySelector(".row-button") as HTMLElement);
  expect(within(plain).getByText(W.kept(second.name))).toBeTruthy();
  await waitFor(() => expect((within(form()).getByRole("textbox", { name: "할 일" }) as HTMLInputElement).value).toBe(""));

  type(`@${second.name} 빵 사기`);
  save();
  const named = await waitFor(() => {
    const row = rowOf("빵 사기");
    if (!row) throw new Error("missing row");
    return row;
  });
  expect(source.bodies[1]).toEqual({ agent: second.id, text: "빵 사기", due: null });
  expect(named.querySelector(".title")?.textContent).toBe("빵 사기");
  fireEvent.click(named.querySelector(".row-button") as HTMLElement);
  expect(within(named).getByText(W.kept(second.name))).toBeTruthy();

  const field = () => within(form()).getByRole("textbox", { name: "할 일" }) as HTMLInputElement;
  const mention = `@${second.name} 우유 다시`;
  vi.spyOn(source, "addItem").mockResolvedValueOnce({ ok: false, status: 400, detail: "refused" });
  type(mention);
  save();
  await waitFor(() => expect(field().value).toBe(mention));
  expect(within(form()).getByTestId("write-error").textContent).not.toBe("");

  const dueField = () => within(form()).getByLabelText(W.due) as HTMLInputElement;
  let finish: (result: { ok: false; status: number; detail: string }) => void = () => {};
  vi.spyOn(source, "addItem").mockImplementationOnce(() => new Promise((resolve) => { finish = resolve; }));
  type("첫째 항목");
  fireEvent.input(dueField(), { target: { value: "2026-12-20" } });
  save();
  type("둘째 항목");
  finish({ ok: false, status: 400, detail: "refused" });
  await waitFor(() => expect(field().value).toBe("둘째 항목"));
  expect(dueField().value).toBe("");

  vi.spyOn(source, "addItem").mockImplementationOnce(() => new Promise((resolve) => { finish = resolve; }));
  type("날짜만 바꾼 줄");
  fireEvent.input(dueField(), { target: { value: "2026-12-01" } });
  save();
  fireEvent.input(dueField(), { target: { value: "2026-12-25" } });
  finish({ ok: false, status: 400, detail: "refused" });
  await waitFor(() => expect(dueField().value).toBe("2026-12-25"));
  expect(field().value).toBe("");
});

/** A copy the page keeps, in memory, so a second store is the same page opened again. */
function keptCopy(): StoredCopy {
  let snapshot: StoredSnapshot | null = null;
  return {
    load: () => snapshot,
    save(next) {
      snapshot = next;
    },
    clear() {
      snapshot = null;
    },
  };
}

/** The cards scene, plus the done task k-204 in the first agent's chat. An answered question is already a card there. */
class ChatWithDoneTask extends SyntheticSource {
  override async agentTalkHistory(agent: string) {
    const result = await super.agentTalkHistory(agent);
    if (result.kind !== "data") return result;
    if (!result.data.messages.some((message) => message.ref?.kind === "item" && message.ref.id === "k-204")) {
      result.data.messages.push({ id: "card-k-204", role: "assistant", content: "", timestamp: 1, ref: { kind: "item", id: "k-204" } });
    }
    return result;
  }
}

function drawnCard(view: ReturnType<typeof render>, id: string): HTMLElement | null {
  return view.container.querySelector(`[data-testid=item-card][data-item=${id}]`);
}

async function openKept(source: SyntheticSource, stored: StoredCopy) {
  setWide(true);
  window.history.replaceState(null, "", "/app/#/todos?chat=ag-1");
  const view = render(<App store={new Store(source, { stored })} />);
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  return view;
}

// lina-app#318: an answered question and a done task stay in the chat after 더 보기 of the finished rows, and a reload
// draws both from the copy the page kept.
test("an answered question and a done task stay in the chat after 더 보기, and after a reload", async () => {
  const source = new ChatWithDoneTask({ cards: true, manyFinished: true });
  const answered = await source.answer("c-ask-1", { option: "가족만" });
  expect(answered.ok).toBe(true);
  const stored = keptCopy();
  const view = await openKept(source, stored);
  await waitFor(() => {
    expect(drawnCard(view, "c-ask-1")?.textContent).toContain("가족만");
    expect(drawnCard(view, "k-204")?.textContent).toContain("체크리스트 쓰기");
  });
  (await waitFor(() => view.getByTestId("todo-finished-toggle"))).click();
  (await waitFor(() => within(view.getByTestId("todo-finished")).getByText("더 보기"))).click();
  await waitFor(() => expect(view.getByTestId("todo-finished-toggle").textContent).not.toContain("+"));
  await waitFor(() => {
    expect(drawnCard(view, "c-ask-1")?.textContent).toContain("가족만");
    expect(drawnCard(view, "k-204")?.textContent).toContain("체크리스트 쓰기");
  });

  view.unmount();
  // The stream stays down, so a reload draws the chat from the kept copy alone.
  const again = new ChatWithDoneTask({ scene: source.scene, cards: true, manyFinished: true, live: "down" });
  setWide(true);
  window.history.replaceState(null, "", "/app/#/todos?chat=ag-1");
  const reloaded = render(<App store={new Store(again, { stored })} />);
  await waitFor(() => {
    expect(drawnCard(reloaded, "c-ask-1")?.textContent).toContain("가족만");
    expect(drawnCard(reloaded, "k-204")?.textContent).toContain("체크리스트 쓰기");
  });
});
