import { act, cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import type { GoalItem, TodoItem } from "../../client/src/api/client";
import { READING_WORD, STATE_WORD, THREAD_WORD, W } from "../../client/src/words";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp, typeText } from "./test/helpers";

afterEach(async () => { await act(async () => cleanup()); vi.restoreAllMocks(); localStorage.clear(); });

// T12 is a question of ag-3 that offers nothing to choose from.
const QUESTION = "T12";
function scene({ judgement = false } = {}) {
  const source = new SyntheticSource({ todoList: true });
  const question = source.scene.rows.find((row): row is TodoItem => row.id === QUESTION)!;
  question.todo.judgement = judgement;
  return { source, question, sent: vi.spyOn(source, "answer") };
}
type View = Awaited<ReturnType<typeof openApp>>;
const fieldIn = (place: HTMLElement) => within(place).getByRole("textbox", { name: W.answerField }) as HTMLInputElement;
const sendIn = (place: HTMLElement) => within(place).getByRole("button", { name: W.answerSend }) as HTMLButtonElement;

const PLACES: readonly [string, string, (view: View) => Promise<HTMLElement>][] = [
  ["the chat", "#/talk/ag-3", (view) => waitFor(() => { const card = view.getByTestId("agent-talk").querySelector<HTMLElement>(`.item-card[data-item="${QUESTION}"]`); expect(card).toBeTruthy(); return card!; })],
  ["My to-dos", "#/todos", async (view) => {
    const row = await waitFor(() => view.getAllByTestId("todo-row").find((each) => each.dataset.id === QUESTION)!);
    fireEvent.click(row.querySelector(".todo-decision")!);
    return view.findByTestId("todo-open");
  }],
  ["the opened to-do", `#/items/${QUESTION}`, (view) => view.findByTestId("screen-item")],
];

for (const wide of [true, false]) for (const judgement of [false, true]) for (const [place, hash, open] of PLACES) {
  test(`${judgement ? "a judgement" : "a question"} without options is answered in ${place} on a ${wide ? "wide window" : "phone"} (lina#2926)`, async () => {
    const { source, question, sent } = scene({ judgement }), view = await openApp(hash, { source, wide });
    const at = await open(view);
    expect(sendIn(at).disabled).toBe(true);
    typeText(fieldIn(at), "  배송, 환불, 교환  ");
    fireEvent.click(sendIn(at));
    await waitFor(() => expect(sent).toHaveBeenCalledWith(QUESTION, { text: "배송, 환불, 교환" }));
    expect([question.state, question.todo.answer]).toEqual(["done", "배송, 환불, 교환"]);
    // Another question of the same agent keeps its own field.
    await waitFor(() => expect(view.container.querySelectorAll(`[data-item="${QUESTION}"] form, [data-id="${QUESTION}"] form, [data-testid=screen-item] form`)).toHaveLength(0));
  });
}

test("an answer that was not taken stays in its field, and blank words are never sent (lina#2926)", async () => {
  const { source, sent } = scene(), view = await openApp(`#/items/${QUESTION}`, { source }), at = await view.findByTestId("screen-item");
  typeText(fieldIn(at), "   ");
  fireEvent.submit(fieldIn(at).form!);
  expect(sent).not.toHaveBeenCalled();
  sent.mockResolvedValueOnce({ ok: false, status: 500, code: null, detail: "x" } as never);
  typeText(fieldIn(at), "배송");
  fireEvent.click(sendIn(at));
  await within(at).findByTestId("write-error");
  expect(fieldIn(at).value).toBe("배송");
  expect(sendIn(at).disabled).toBe(false);
});

test("a device that may not answer sees why on the field and sends nothing (lina#2926)", async () => {
  const { source, sent } = scene();
  (source as unknown as { refusal: () => string }).refusal = () => "not_owner_device";
  const view = await openApp(`#/items/${QUESTION}`, { source }), at = await view.findByTestId("screen-item");
  await waitFor(() => expect(fieldIn(at).readOnly).toBe(true));
  expect(document.getElementById(fieldIn(at).getAttribute("aria-describedby")!)!.textContent).toBe(W.answerRefused.not_owner_device);
  fireEvent.submit(fieldIn(at).form!);
  expect(sent).not.toHaveBeenCalled();
});

test("only a question without options has a field of its own (lina#2926)", async () => {
  for (const id of ["T2", "T3"]) {
    const view = await openApp(`#/items/${id}`, { source: scene().source });
    await view.findByTestId("item-keeper");
    expect(view.queryByRole("textbox", { name: W.answerField }), id).toBeNull();
    view.unmount();
  }
});

/** G12 is a goal that the open judgements keep from starting. */
function held(waits: boolean) {
  const { source } = scene({ judgement: true }), goal = source.scene.rows.find((row): row is GoalItem => row.id === "G12")!;
  if (!waits) goal.detail = [];
  return source;
}

for (const wide of [true, false]) test(`a goal that is held back says so and leads to what it waits for on a ${wide ? "wide window" : "phone"} (lina#2926)`, async () => {
  for (const waits of [true, false]) {
    const word = waits ? READING_WORD.ceiling : STATE_WORD.planned;
    const view = await openApp("#/talk", { source: held(waits), wide });
    await waitFor(() => expect(document.querySelector('.goal-row[data-goal="G12"] .state-pill')?.textContent).toBe(word));
    view.unmount();

    const page = await openApp("#/threads/ag-2/G12", { source: held(waits), wide });
    await waitFor(() => expect(page.getByTestId("thread-progress").querySelector("strong")!.textContent).toBe(word));
    if (!waits) expect(page.queryByTestId("thread-held")).toBeNull();
    else {
      await waitFor(() => expect(page.getByTestId("thread-held").textContent).toBe(`${THREAD_WORD.heldBy(1)}${THREAD_WORD.heldWhy}`));
      fireEvent.click(page.getByTestId("thread-held"));
      await waitFor(() => expect(window.location.hash).toBe("#/todos"));
      const kind = (await waitFor(() => page.getAllByTestId("todo-row").find((each) => each.dataset.id === QUESTION)!)).querySelector("[data-testid=todo-kind]")!;
      expect(kind.textContent).toBe(W.judgement);
    }
    page.unmount();
  }
});
