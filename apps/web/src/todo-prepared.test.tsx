import { act, cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, describe, expect, test, vi } from "vitest";
import type { TodoItem } from "../../client/src/api/client";
import { SyntheticSource } from "./data/synthetic-source";
import { preparedFile, type Prepared } from "../../client/src/model/items";
import { href } from "./router";
import { makeTodo, openApp } from "./test/helpers";
import { localDay } from "../../client/src/model";
import { dayLabel } from "../../client/src/time";
import { W } from "../../client/src/words";

afterEach(async () => {
  await act(async () => cleanup());
  vi.restoreAllMocks();
  document.body.innerHTML = "";
});

const RUN = "00000000-0000-4000-8000-00000000f001";
const DESK: Prepared["results"] = { kind: "desk", repo: "inbox", path: "trip/견적 비교.md" };
const ARTIFACT: Prepared["results"] = { kind: "artifact", run: RUN, name: "out/견적.pdf" };

function sceneWith(todo: (keeper: string, other: string, now: number) => TodoItem) {
  const now = Math.floor(Date.now() / 1000), source = new SyntheticSource({ now });
  const [keeper, other] = source.scene.agents.agents;
  const row = todo(keeper.id, other.id, now);
  source.scene.rows.push(row);
  return { source, row, keeper, other };
}

const assignedTodo = (results: Prepared["results"]) => (keeper: string, other: string, now: number) => makeTodo({
  id: "prep-1", title: "숙소 예약", agent: keeper, state: "not_started", since: now - 60,
  todo: { opened_by: "person", endable: true, assignedAgent: other, prepared: { line: "숙소 세 곳의 견적을 모아 비교함", results, needs: "결제는 직접", by: other, at: now - 120 } },
});

describe("a to-do's assigned agent and what it prepared (lina#1187)", () => {
  test("a prepared file opens on the Desk once committed, else as the run's own file", () => {
    expect(preparedFile(DESK, false)).toEqual({ name: "견적 비교.md", route: { name: "file", repo: "inbox", path: "trip/견적 비교.md" } });
    expect(href(preparedFile(DESK, false)!.route!)).toBe(`#/desk/inbox/trip/${encodeURIComponent("견적 비교.md")}`);
    expect(href(preparedFile(ARTIFACT, false)!.route!)).toBe(`#/runs/${RUN}/out/${encodeURIComponent("견적.pdf")}`);
    // The work app has no Desk screen: the name stays, with nothing to follow.
    expect(preparedFile(DESK, true)).toEqual({ name: "견적 비교.md", route: null });
    expect(preparedFile(null, false)).toBeNull();
  });

  test("the list row carries the assigned agent's face and its open panel the record with a Desk link", async () => {
    const { source, other } = sceneWith(assignedTodo(DESK));
    const view = await openApp("#/todos", { source });
    const row = await waitFor(() => view.getAllByTestId("todo-row").find((r) => r.dataset.id === "prep-1")!);
    expect(within(row).getByTestId("todo-assigned").getAttribute("aria-label")).toBe(W.preparer(other.name));
    expect(within(row).queryByTestId("prepared")).toBeNull();
    fireEvent.click(row.querySelector(".row-button")!);
    const prepared = within(within(row).getByTestId("todo-open")).getByTestId("prepared");
    expect(prepared.textContent).toContain("숙소 세 곳의 견적을 모아 비교함");
    expect(within(prepared).getByTestId("prepared-needs").textContent).toBe(W.needs("결제는 직접"));
    expect(within(prepared).getByRole("link", { name: "견적 비교.md" }).getAttribute("href")).toBe(href({ name: "file", repo: "inbox", path: "trip/견적 비교.md" }));
  });

  test("a to-do under its agent's words is light until something is prepared for it", async () => {
    const { source, row, keeper } = sceneWith(assignedTodo(ARTIFACT));
    const now = Math.floor(Date.now() / 1000), plain = makeTodo({ id: "plain-1", title: "열쇠 맡기기", agent: keeper.id, state: "not_started", since: now - 60, todo: { opened_by: "person", endable: true } });
    const later = { ...plain, id: "plain-2" };
    source.scene.rows.push(plain, later);
    const card = (id: string, at: number) => ({ id: `card-${id}`, role: "assistant" as const, content: "", text: "", timestamp: now - at, ref: { kind: "item" as const, id } });
    const words = (id: string, role: "user" | "assistant", at: number) => ({ id, role, content: "챙길 일이에요.", text: "챙길 일이에요.", timestamp: now - at });
    vi.spyOn(source, "agentTalkHistory").mockResolvedValue({ kind: "data", at: now, data: { agent: keeper.id, session_id: `app-${keeper.id}`, messages: [words("m-1", "assistant", 50), card(row.id, 49), card(plain.id, 48), words("m-2", "user", 47), card(later.id, 46)] } });
    const view = await openApp(`#/talk/${keeper.id}`, { source });
    const shown = (id: string) => view.getAllByTestId("item-card").find((each) => each.dataset.item === id)!;
    await waitFor(() => expect(shown(later.id)).toBeTruthy());
    expect(shown(plain.id).classList.contains("is-attached")).toBe(true);
    expect(shown(row.id).classList.contains("is-attached")).toBe(false);
    // After the person's own words it is not a part of the agent's.
    expect(shown(later.id).classList.contains("is-attached")).toBe(false);
  });

  test("a to-do's card says in words how many days are left within a week or past, and only its date once it is done", async () => {
    const { source, row, keeper } = sceneWith((agent, _other, now) => makeTodo({ id: "late-1", title: "열쇠 맡기기", agent, state: "not_started", since: now - 60, due: "2020-12-05", todo: { opened_by: "person", endable: true } }));
    const done = makeTodo({ ...row, id: "done-1", state: "done", todo: { ...row.todo, answered_by: "person", answer: "" } }), now = row.since + 60;
    const early = { ...done, id: "done-2", due: localDay(now + 3 * 86_400) };
    const [soon, far] = [3, 10].map((days) => ({ ...row, id: `in-${days}`, due: localDay(now + days * 86_400) }));
    source.scene.rows.push(done, early, soon, far);
    const messages = [row, done, early, soon, far].map(({ id }, at) => ({ id: `card-${id}`, role: "assistant" as const, content: "", text: "", timestamp: now - 40 + at, ref: { kind: "item" as const, id } }));
    vi.spyOn(source, "agentTalkHistory").mockResolvedValue({ kind: "data", at: now, data: { agent: keeper.id, session_id: `app-${keeper.id}`, messages } });
    const view = await openApp(`#/talk/${keeper.id}`, { source });
    const shown = (id: string) => view.getAllByTestId("item-card").find((each) => each.dataset.item === id)!;
    await waitFor(() => expect(shown(far.id)).toBeTruthy());
    expect(shown(row.id).textContent).toContain(W.dueOverdue);
    expect(shown(soon.id).querySelector(".due-date")!.textContent).toBe(W.dueIn(3));
    for (const { id, due } of [done, early, far]) expect(shown(id).querySelector(".due-date")!.textContent).toBe(dayLabel(due!));
  });

  test("the item detail and the card show the record with the run's file", async () => {
    const { source, other } = sceneWith(assignedTodo(ARTIFACT));
    const view = await openApp("#/items/prep-1", { source });
    const box = await waitFor(() => view.getByTestId("item-prepared"));
    expect(within(box).getByTestId("prepared-agent").textContent).toBe(W.preparer(other.name));
    expect(within(box).getByRole("link", { name: "견적.pdf" }).getAttribute("href")).toBe(href({ name: "result", run: RUN, path: "out/견적.pdf" }));
    expect([...box.querySelectorAll("p")].at(-1)?.textContent).toBe("2분 전");
    view.unmount();

    // Reassigned, the record keeps who wrote it.
    const moved = sceneWith((keeper, other, now) => { const row = assignedTodo(ARTIFACT)(keeper, other, now); return { ...row, todo: { ...row.todo, assignedAgent: keeper } }; });
    const again = await openApp("#/items/prep-1", { source: moved.source });
    const record = await waitFor(() => again.getByTestId("item-prepared"));
    expect(within(record).queryByTestId("prepared-agent")).toBeNull();
    expect([...record.querySelectorAll("p")].at(-1)?.textContent).toBe(`${moved.other.name} · 2분 전`);
    again.unmount();

    const talk = sceneWith(assignedTodo(ARTIFACT));
    const keeper = talk.keeper.id;
    vi.spyOn(talk.source, "agentTalkHistory").mockResolvedValue({ kind: "data", data: { agent: keeper, session_id: "s", messages: [{ id: "m1", role: "assistant", content: "", timestamp: 1, ref: { kind: "item", id: "prep-1" } }] }, at: 1 });
    const chat = await openApp(`#/talk/${keeper}`, { source: talk.source });
    const card = await waitFor(() => within(chat.getByTestId("agent-talk")).getAllByTestId("item-card").find((c) => c.dataset.item === "prep-1")!);
    const lines = within(card).getByTestId("prepared");
    expect(lines.textContent).toContain("숙소 세 곳의 견적을 모아 비교함");
    expect(within(lines).getByRole("link", { name: "견적.pdf" })).toBeTruthy();
  });

  test("a to-do with neither field, or assigned to its own keeper with no record, draws nothing more", async () => {
    const { source } = sceneWith((keeper, _other, now) => makeTodo({ id: "plain", title: "우편 확인", agent: keeper, state: "not_started", since: now, todo: { opened_by: "person", endable: true } }));
    const keeper = source.scene.rows.find((r) => r.id === "plain")!.agent;
    source.scene.rows.push(makeTodo({ id: "self", title: "택배 확인", agent: keeper, state: "not_started", todo: { opened_by: "person", endable: true, assignedAgent: keeper } }));
    const view = await openApp("#/todos", { source });
    for (const id of ["plain", "self"]) {
      const row = await waitFor(() => view.getAllByTestId("todo-row").find((r) => r.dataset.id === id)!);
      fireEvent.click(row.querySelector(".row-button")!);
      expect(within(row).queryByTestId("todo-assigned")).toBeNull();
      expect(within(row).queryByTestId("prepared")).toBeNull();
    }
    view.unmount();
    const detail = await openApp("#/items/plain", { source });
    expect(detail.queryByTestId("item-prepared")).toBeNull();
  });
});
