import { cleanup, fireEvent, screen, waitFor } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import type { WorkSearch } from "./api/client";
import { HttpSource } from "./data/http-source";
import type { WriteResult } from "./data/source";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp } from "./test/helpers";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

async function palette(source: SyntheticSource) {
  await openApp("#/talk", { source });
  fireEvent.click(screen.getByTestId("chat-search"));
  const field = screen.getByRole("textbox", { name: "검색" });
  return (value: string) => fireEvent.input(field, { target: { value } });
}

test("the current response owns the rows even when older work finishes later", async () => {
  let finish!: (value: WriteResult<WorkSearch>) => void;
  const source = new SyntheticSource(), first = new Promise<WriteResult<WorkSearch>>((resolve) => { finish = resolve; });
  const search = vi.spyOn(source, "searchWork").mockReturnValueOnce(first).mockResolvedValueOnce({ ok: true, data: { matches: [
    { kind: "goal", title: "마감된 자료", id: "old", agent: "ag-1" },
    { kind: "idea", title: "자료 초안", path: "draft.md" },
    { kind: "goal", title: "자료 정리", id: "next", agent: "ag-1" },
  ] } }).mockResolvedValueOnce({ ok: false, status: 403, detail: null });
  const type = await palette(source);
  type("백업");
  await waitFor(() => expect(search).toHaveBeenCalledTimes(1));
  expect(screen.queryByTestId("search-none")).toBeNull();
  expect(screen.queryByTestId("search-row")).toBeNull();
  type("자료");
  await screen.findByText("마감된 자료");
  expect(search.mock.calls[0][1]?.aborted).toBe(true);
  finish({ ok: true, data: { matches: [] } });
  await first;
  expect(screen.getAllByTestId("work-group").map((el) => el.dataset.kind)).toEqual(["goal", "idea"]);
  expect(screen.getAllByTestId("search-row").map((el) => el.dataset.kind)).toEqual(["goal", "goal", "idea"]);
  type("새 자료");
  expect(screen.queryByTestId("search-row")).toBeNull();
  await screen.findByTestId("work-search-failed");
  expect(screen.queryByTestId("search-none")).toBeNull();
});

test("a file opens the artifact belonging to the matching run, and back returns to the chat list", async () => {
  const source = new SyntheticSource(), load = vi.spyOn(source, "runFile");
  const type = await palette(source), before = location.hash;
  type("기록 요");
  fireEvent.click(await screen.findByText("백업 기록 요약"));
  await waitFor(() => expect(load).toHaveBeenCalledWith(expect.any(String), "백업 기록 요약"));
  expect(screen.queryByTestId("search-palette")).toBeNull();
  expect(location.hash).not.toBe(before);
  history.back();
  await waitFor(() => expect(location.hash).toBe(before));
});

test("work and conversation matches share one list, and each opens and comes back", async () => {
  const source = new SyntheticSource(), agent = source.scene.agents.agents[0].id;
  vi.spyOn(source, "searchTalk").mockResolvedValue({ kind: "data", at: 0, data: { matches: [{ agent, session_id: `app-${agent}`, id: "msg-1", timestamp: 1765000000, preview: "기록 요약 보냈어요" }] } });
  const type = await palette(source), before = location.hash;
  type("기록 요");
  await screen.findByText("기록 요약 보냈어요");
  await screen.findByText("백업 기록 요약");
  expect(screen.getAllByTestId("search-row").map((el) => el.dataset.kind).at(-1)).toBe("talk");
  expect(screen.getAllByTestId("work-group").map((el) => [el.dataset.kind, el.textContent]).at(-1)).toEqual(["talk", "대화"]);
  fireEvent.click(screen.getByText("기록 요약 보냈어요"));
  await waitFor(() => expect(location.hash).toContain("message=msg-1"));
  expect(screen.queryByTestId("search-palette")).toBeNull();
  history.back();
  await waitFor(() => expect(location.hash).toBe(before));
  fireEvent.click(screen.getByTestId("chat-search"));
  fireEvent.input(screen.getByRole("textbox", { name: "검색" }), { target: { value: "기록 요" } });
  fireEvent.click(await screen.findByText("백업 기록 요약"));
  await waitFor(() => expect(location.hash).not.toBe(before));
  history.back();
  await waitFor(() => expect(location.hash).toBe(before));
});

test("search sends the text only in an authenticated core request body", async () => {
  const fetch = vi.fn<typeof globalThis.fetch>().mockResolvedValue(Response.json({ matches: [] }));
  const source = new HttpSource("web", { fetch, token: () => "fixture" });
  await source.searchWork("공유");
  expect(fetch).toHaveBeenCalledWith("/api/lina/goals/search", expect.objectContaining({ method: "POST", body: JSON.stringify({ query: "공유" }), headers: expect.objectContaining({ "X-Lina-Token": "fixture" }) }));
});
