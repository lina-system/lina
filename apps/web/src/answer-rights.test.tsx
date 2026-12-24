import { act, cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { nowSeconds } from "../../client/src/data/source";
import { W } from "../../client/src/words";
import { SyntheticSource } from "./data/synthetic-source";
import { LAYOUT_IDS } from "./fixtures/chat-layout";
import { openApp } from "./test/helpers";

afterEach(async () => { await act(async () => cleanup()); vi.restoreAllMocks(); document.body.innerHTML = ""; });

const scene = (device: "owner" | "other" = "owner") => new SyntheticSource({ now: nowSeconds(), layout: true, device });
const cardOf = (view: { getByTestId(id: string): HTMLElement }, id: string) => view.getByTestId("agent-talk").querySelector<HTMLElement>(`.item-card[data-item="${id}"]`)!;
const buttons = (card: HTMLElement) => within(within(card).getByRole("group")).getAllByRole("button");
/** What a screen reader says of each button beyond its name; null when it can be pressed. */
const refusals = (card: HTMLElement) => buttons(card).map((b) => (b.getAttribute("aria-disabled") === "true" ? document.getElementById(b.getAttribute("aria-describedby")!)!.textContent : null));

test("a card refuses exactly the answers the core does not take from this device and says why to a screen reader alone (lina#1770)", async () => {
  const source = scene("other"), sent = vi.spyOn(source, "answer"), view = await openApp("#/talk/ag-1", { source });
  const approval = await waitFor(() => { const card = cardOf(view, LAYOUT_IDS.waiting); expect(card).toBeTruthy(); return card; }), question = cardOf(view, LAYOUT_IDS.ask);
  expect(refusals(approval)).toEqual([W.answerRefused.not_owner_device, W.answerRefused.not_owner_device]);
  expect(within(approval).getByTestId("refused-why").className).toBe("visually-hidden");
  for (const button of buttons(approval)) fireEvent.click(button);
  expect(sent).not.toHaveBeenCalled();
  expect(refusals(question)).toEqual([null, null, null]);
  fireEvent.click(buttons(question)[0]);
  await waitFor(() => expect(sent).toHaveBeenCalledWith(LAYOUT_IDS.ask, { option: "90일" }));
});

test("an open card follows a change of the device's rights without a reload (lina#1770)", async () => {
  const source = scene(), view = await openApp("#/talk/ag-1", { source });
  await waitFor(() => expect(refusals(cardOf(view, LAYOUT_IDS.waiting))).toEqual([null, null]));
  const card = cardOf(view, LAYOUT_IDS.waiting);
  for (const [device, said] of [["other", W.answerRefused.not_owner_device], ["unknown", W.answerRefused.device_unknown], ["owner", null]] as const) {
    act(() => source.deviceBecomes(device));
    await waitFor(() => expect(refusals(card)).toEqual([said, said]), { timeout: 5000 });
  }
  expect(cardOf(view, LAYOUT_IDS.waiting)).toBe(card);
}, 20_000);

test("an answer the core refuses for the device after the card was drawn says so on the card (lina#1770)", async () => {
  const source = scene(), view = await openApp("#/talk/ag-1", { source });
  await waitFor(() => expect(refusals(cardOf(view, LAYOUT_IDS.waiting))).toEqual([null, null]));
  vi.spyOn(source, "answer").mockResolvedValueOnce({ ok: false, status: 403, code: "not_owner_device", detail: "x" });
  fireEvent.click(buttons(cardOf(view, LAYOUT_IDS.waiting))[0]);
  await waitFor(() => expect(within(cardOf(view, LAYOUT_IDS.waiting)).getByTestId("write-error").textContent).toBe(W.answerRefused.not_owner_device));
});

test("an answered approval is opened again only where the core allows it, an ordinary question everywhere (lina#1770)", async () => {
  const source = scene("other"), reopened = vi.spyOn(source, "reopen"), view = await openApp("#/todos", { source });
  fireEvent.click(await waitFor(() => view.getByTestId("todo-finished-toggle")));
  const mark = (id: string) => view.getAllByTestId("finished-row").find((row) => row.dataset.id === id)!.querySelector<HTMLElement>("button.item-card-mark")!;
  const approval = mark(LAYOUT_IDS.approved);
  expect([approval.getAttribute("aria-disabled"), document.getElementById(approval.getAttribute("aria-describedby")!)!.textContent]).toEqual(["true", W.reopenRefused.not_owner_device]);
  fireEvent.click(approval);
  expect(reopened).not.toHaveBeenCalled();
  expect(mark(LAYOUT_IDS.answered).hasAttribute("aria-disabled")).toBe(false);
  fireEvent.click(mark(LAYOUT_IDS.answered));
  await waitFor(() => expect(reopened).toHaveBeenCalledWith(LAYOUT_IDS.answered));
});
