import { act, cleanup, fireEvent, waitFor } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import type { AccessRead } from "../../client/src/views/access-model";
import type { Store } from "../../client/src/data/store";
import { W } from "../../client/src/words";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp, openGate, openGoalTab, settle, typeText } from "./test/helpers";
import { setTalkTarget } from "./ui/talk-target";

afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.unstubAllGlobals(); });

const TEXT = "protected source text";

/** The batch that follows a withdrawal: it names no event, so it is an ordinary one, read at most every 3 s. */
function laterBatch(store: Store, seconds = 4) {
  const now = Date.now() + seconds * 1000;
  vi.spyOn(Date, "now").mockReturnValue(now);
  act(() => store.refreshViews(false));
}

async function openSource() {
  const source = new SyntheticSource();
  const core = { answer: "allowed" as "allowed" | "withdrawn" | "failed" | "thrown", gate: Promise.resolve() };
  source.goalSources = async (goal) => {
    const { answer, gate } = core;
    await gate;
    if (answer === "thrown") throw new Error("no answer");
    if (answer === "failed") return { kind: "failed", offline: false, at: 1 };
    const origin = { file: { repo: "inbox", path: "news.txt" }, version: "original", commit: "first" };
    return { kind: "data", at: 1, data: { goal, sources: [answer === "allowed" ? { instruction: "i1", origin, text: TEXT, files: [] } : { instruction: "i1", files: [] }] } };
  };
  const view = await openApp("#/talk/ag-3/items/G3", { source });
  await openGoalTab(view, "results");
  await waitFor(() => expect(view.store.live).toBe("open"));
  const button = await view.findByRole("button", { name: /original/ });
  button.focus();
  fireEvent.click(button);
  await view.findByText(TEXT);
  return { view, core, button };
}

test.each(["withdrawn", "failed", "thrown"] as const)("an open source text goes away when its next read is %s, and the button keeps focus", async (answer) => {
  const { view, core, button } = await openSource();
  core.answer = answer;
  laterBatch(view.store);
  await waitFor(() => expect(view.queryByText(TEXT)).toBeNull());
  expect(view.getByText(W.sourceHidden).getAttribute("role")).toBe("status");
  expect(document.activeElement).toBe(button);
  core.answer = "allowed";
  laterBatch(view.store);
  await view.findByText(TEXT);
});

test("neither a late older answer nor a read that never ends brings a withdrawn text back", async () => {
  const { view, core } = await openSource();
  const late = openGate();
  core.gate = late.promise;
  laterBatch(view.store);
  core.answer = "withdrawn";
  core.gate = Promise.resolve();
  laterBatch(view.store, 16);
  await waitFor(() => expect(view.queryByText(TEXT)).toBeNull());
  late.open();
  await act(() => settle());
  expect(view.queryByText(TEXT)).toBeNull();
});

test("a lost connection hides an open source text until it is read again", async () => {
  const { view, core } = await openSource();
  act(() => view.store.setLive("down"));
  await view.findByText(W.sourceHidden);
  laterBatch(view.store);
  await act(() => settle());
  expect(view.queryByText(TEXT)).toBeNull();
  const gate = openGate();
  core.gate = gate.promise;
  act(() => view.store.setLive("open"));
  await waitFor(() => expect(view.queryByText(W.sourceHidden)).toBeNull());
  expect(view.queryByText(TEXT)).toBeNull();
  gate.open();
  await view.findByText(TEXT);
});

test.each(["window", "page"])("an open source text closes when the %s is left", async (left) => {
  const { view, button } = await openSource();
  if (left === "window") fireEvent.blur(window);
  else {
    vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
    fireEvent(document, new Event("visibilitychange"));
  }
  await waitFor(() => expect(view.queryByText(TEXT)).toBeNull());
  expect(button.getAttribute("aria-expanded")).toBe("false");
});

const held: AccessRead = { ok: true, file: "f1", agents: [{ agent: "ag-3", can: "read", by: "owner", granted_at: null }] };
const none: AccessRead = { ok: true, file: "f1", agents: [] };
const FIRST = "a".repeat(40), SECOND = "b".repeat(40);

test.each<[string, AccessRead, readonly { access: AccessRead; version: string; lost: boolean }[]]>([
  ["the agent's access is taken back", held, [{ access: none, version: FIRST, lost: true }]],
  ["access given after the choice is taken back", none, [{ access: held, version: FIRST, lost: false }, { access: none, version: FIRST, lost: true }]],
  ["another file is at its path", held, [{ access: { ...held, file: "f2" }, version: FIRST, lost: true }]],
  ["the file has a new version", held, [{ access: held, version: SECOND, lost: true }]],
  ["its access could not be read first", held, [{ access: { ok: false, code: "failed" }, version: FIRST, lost: false }, { access: none, version: FIRST, lost: true }]],
])("a chosen source fails when %s, and the typed text stays", async (_when, first, steps) => {
  const source = new SyntheticSource();
  let access = first, version = FIRST;
  const reads = vi.spyOn(source, "deskAccess").mockImplementation(async () => access);
  source.deskFile = async () => ({ ok: true, kind: "bytes", size: 1, blob: new Blob(["x"]), etag: `"${version}"` });
  const view = await openApp("#/talk/ag-3", { source });
  act(() => setTalkTarget(view.store, "ag-3", { kind: "goal", id: "G3" }));
  const picker = await view.findByRole("combobox", { name: W.sourcePick }) as HTMLSelectElement;
  const file = picker.options[1].value;
  fireEvent.change(picker, { target: { value: file } });
  const chosen = () => view.getByRole("button", { name: W.sourceClear }).textContent;
  await waitFor(() => expect(chosen()).toContain(file));
  await waitFor(() => expect(reads).toHaveBeenCalledTimes(2));
  await act(() => settle());
  const field = view.getByRole("textbox", { name: "메시지" }) as HTMLTextAreaElement;
  typeText(field, "이 자료로 정리해줘");
  for (const step of steps) {
    ({ access, version } = step);
    const before = reads.mock.calls.length;
    laterBatch(view.store);
    expect(reads).toHaveBeenCalledTimes(before + 1);
    await act(() => settle());
    expect(chosen()).toContain(step.lost ? W.sourceFailed : file);
  }
  expect(view.getByText(W.sourceFailed).getAttribute("role")).toBe("status");
  fireEvent.click(view.getByRole("button", { name: "보내기" }));
  expect(field.value).toBe("이 자료로 정리해줘");
});
