import { act, fireEvent } from "@testing-library/preact";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { BACKOFF_BASE_MS, LIVE_SETTLE_MS } from "../../client/src/data/live";
import { SyntheticSource } from "./data/synthetic-source";
import { FAKE_TIMERS, holdReads, openFakeApp, settle, typeText } from "./test/helpers";
import { TOAST_MS } from "./ui/actions";
import { setTalkTarget } from "./ui/talk-target";

beforeEach(() => { vi.useFakeTimers(FAKE_TIMERS); vi.stubEnv("PROD", true); });
afterEach(() => { vi.useRealTimers(); vi.unstubAllEnvs(); vi.unstubAllGlobals(); });

const page = (entry: string) => new Response(`<script type="module" src="/app/assets/${entry}.js"></script>`);
const cutOff = () => new Response(new ReadableStream({ start: (body) => body.error(new TypeError("cut off")) }));

test("a connection back before the settle time asks for a new build, a cut answer is no offer, and a notice only covers it", async () => {
  const answers = [new Response("<p></p>"), cutOff(), page("next")], fetched = vi.fn(async () => answers.shift() ?? Response.error());
  vi.stubGlobal("fetch", fetched);
  document.body.textContent = "";
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), view = await openFakeApp("#/todos", source);
  const reconnect = async () => {
    const opened = source.stream.length;
    await act(async () => { source.dropStreams(); await vi.advanceTimersByTimeAsync(BACKOFF_BASE_MS); });
    expect(source.stream.length).toBe(opened + 1);
    expect(view.store.live).toBe("open");
  };
  expect(BACKOFF_BASE_MS).toBeLessThan(LIVE_SETTLE_MS);
  while (answers.length > 1) await reconnect();
  expect(view.queryByTestId("update-offer")).toBeNull();
  await reconnect();
  expect((await vi.waitFor(() => view.getByTestId("update-offer"))).textContent).toContain("새 버전");

  // Unsaved text holds the press, and its notice stands in the offer's place until it ends.
  const calls = fetched.mock.calls.length, task = view.getByRole("textbox", { name: "할 일" }) as HTMLInputElement;
  task.value = "적던 할 일";
  fireEvent.input(task);
  await act(async () => { fireEvent.click(view.getByRole("button", { name: "새로고침" })); await vi.advanceTimersByTimeAsync(0); });
  expect(view.getByTestId("toast").textContent).toBe("저장하지 않은 글 있음");
  expect(view.queryByTestId("update-offer")).toBeNull();
  await act(async () => { await vi.advanceTimersByTimeAsync(TOAST_MS); });
  expect(view.getByTestId("update-offer")).toBeTruthy();
  expect(fetched.mock.calls.length).toBe(calls);
});

test("a to-do still being saved holds the press, and its text is back when the core refuses it", async () => {
  vi.stubGlobal("fetch", async () => page("next"));
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), view = await openFakeApp("#/todos", source);
  await vi.waitFor(() => view.getByTestId("update-offer"));
  let refuse = () => {};
  vi.spyOn(source, "addItem").mockReturnValue(new Promise((resolve) => { refuse = () => resolve({ ok: false, status: 503, detail: null }); }));
  const task = view.getByRole("textbox", { name: "할 일" }) as HTMLInputElement;
  typeText(task, "적던 할 일");
  await act(async () => { fireEvent.submit(task.form!); });
  expect(task.value).toBe("");
  await act(async () => { fireEvent.click(view.getByRole("button", { name: "새로고침" })); });
  expect(view.getByTestId("toast").textContent).toBe("보내거나 읽는 중 · 잠시 뒤 다시 시도");
  await act(async () => { refuse(); await settle(); });
  expect(task.value).toBe("적던 할 일");
});

test("a setting that just lost to another window holds the press while the settings are read again, and is then offered", async () => {
  vi.stubGlobal("fetch", async () => page("next"));
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000), settings: "stale" }), view = await openFakeApp("#/settings/devices", source);
  await vi.waitFor(() => view.getByTestId("update-offer"));
  const reads = holdReads(source, "settings");
  await act(async () => { fireEvent.click(view.getByRole("switch", { name: "모래톱 켜기" })); });
  await vi.waitFor(() => expect([reads.waiting(), view.store.writing]).toEqual([true, 0]));
  await act(async () => { fireEvent.click(view.getByRole("button", { name: "새로고침" })); });
  expect(view.getByTestId("toast").textContent).toBe("보내거나 읽는 중 · 잠시 뒤 다시 시도");
  await act(async () => { reads.open(); await settle(); });
  expect((await vi.waitFor(() => view.getByTestId("settings-conflict"))).textContent).toContain("모래톱");
});

test("a goal's source still being read holds the press instead of the page waiting for it", async () => {
  vi.stubGlobal("fetch", async () => page("next"));
  const view = await openFakeApp("#/talk/ag-1");
  await vi.waitFor(() => view.getByTestId("update-offer"));
  await act(async () => { setTalkTarget(view.store, "ag-1", { kind: "goal", id: "G1", source: { kind: "reading", result: new Promise(() => {}) } }); });
  await act(async () => { fireEvent.click(view.getByRole("button", { name: "새로고침" })); });
  expect(view.getByTestId("toast").textContent).toBe("보내거나 읽는 중 · 잠시 뒤 다시 시도");
});
