import { act, cleanup, fireEvent, waitFor } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import type { AccessRead } from "../../client/src/views/access-model";
import { W } from "../../client/src/words";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp, openGate, openGoalTab, typeText } from "./test/helpers";
import { setTalkTarget } from "./ui/talk-target";

afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

const TEXT = "protected source text";

async function openSource() {
  const source = new SyntheticSource();
  const core = { allowed: true, gate: Promise.resolve() };
  source.goalSources = async (goal) => {
    const { allowed } = core;
    await core.gate;
    const origin = { file: { repo: "inbox", path: "news.txt" }, version: "original", commit: "first" };
    return { kind: "data", at: 1, data: { goal, sources: [allowed ? { instruction: "i1", origin, text: TEXT, files: [] } : { instruction: "i1", files: [] }] } };
  };
  const view = await openApp("#/talk/ag-3/items/G3", { source });
  await openGoalTab(view, "results");
  await waitFor(() => expect(view.store.live).toBe("open"));
  fireEvent.click(await view.findByRole("button", { name: /original/ }));
  await view.findByText(TEXT);
  return { view, core };
}

test("an open source text goes away when its access is withdrawn", async () => {
  const { view, core } = await openSource();
  core.allowed = false;
  act(() => view.store.refreshViews(true));
  await waitFor(() => expect(view.queryByText(TEXT)).toBeNull());
  expect(view.getByText(W.sourceHidden)).toBeTruthy();
});

test("a lost connection hides an open source text until it is read again", async () => {
  const { view, core } = await openSource();
  act(() => view.store.setLive("down"));
  await waitFor(() => expect(view.queryByText(TEXT)).toBeNull());
  const gate = openGate();
  core.gate = gate.promise;
  act(() => view.store.setLive("open"));
  await waitFor(() => expect(view.queryByText(W.sourceHidden)).toBeNull());
  expect(view.queryByText(TEXT)).toBeNull();
  gate.open();
  await view.findByText(TEXT);
});

test("a chosen source fails when the agent's access is taken back, and the typed text stays", async () => {
  const source = new SyntheticSource();
  let access: AccessRead = { ok: true, file: "f1", agents: [{ agent: "ag-3", can: "read", by: "owner", granted_at: null }] };
  source.deskAccess = async () => access;
  source.deskFile = async () => ({ ok: true, kind: "bytes", size: 1, blob: new Blob(["x"]), etag: `"${"a".repeat(40)}"` });
  const view = await openApp("#/talk/ag-3", { source });
  act(() => setTalkTarget(view.store, "ag-3", { kind: "goal", id: "G3" }));
  const picker = await view.findByRole("combobox", { name: W.sourcePick }) as HTMLSelectElement;
  const file = picker.options[1].value;
  fireEvent.change(picker, { target: { value: file } });
  await waitFor(() => expect(view.getByRole("button", { name: W.sourceClear }).textContent).toContain(file));
  const field = view.getByRole("textbox", { name: "메시지" }) as HTMLTextAreaElement;
  typeText(field, "이 자료로 정리해줘");
  access = { ok: true, file: "f1", agents: [] };
  act(() => view.store.refreshViews(true));
  await waitFor(() => expect(view.getByRole("button", { name: W.sourceClear }).textContent).toContain(W.sourceFailed));
  fireEvent.click(view.getByRole("button", { name: "보내기" }));
  expect(field.value).toBe("이 자료로 정리해줘");
});
