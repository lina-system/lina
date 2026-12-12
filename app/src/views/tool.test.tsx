// lina#25: one renderer draws any tool an agent composes from the shared parts. Two unlike tools (an empty review queue
// with input, state and filter; a comparison over existing files with preview, select and note) go through the same
// code. A part the app does not know and a source the person may not read are told apart, and typed input survives a
// change of the tool's layout.
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/preact";
import { afterEach, describe, expect, test } from "vitest";
import { ToolView, type ToolRead, type ToolSpec } from "./tool";

afterEach(async () => { await act(async () => cleanup()); });

const queue: ToolSpec = {
  kind: "lina.tool", version: 1, title: "검토 대기",
  sources: [{ id: "q", kind: "desk-folder", repo: "work", path: "review/queue" }],
  parts: [
    { part: "input", into: "q", fields: [{ key: "title", label: "제목" }, { key: "due", label: "기한", type: "date" }] },
    { part: "filter", of: "q", by: "state" },
    { part: "list", of: "q", title: "title", state: "state" },
  ],
};

const compare: ToolSpec = {
  kind: "lina.tool", version: 1, title: "믹스 비교",
  sources: [{ id: "m", kind: "desk-files", files: [{ repo: "music", path: "a/mix-1.wav" }, { repo: "music", path: "a/mix-2.wav" }, { repo: "music", path: "a/mix-3.wav" }] }],
  parts: [
    { part: "preview", of: "m" },
    { part: "select", of: "m", one: true },
    { part: "note", of: "m", into: { repo: "music", path: "a/notes.md" } },
  ],
};

const read = (over: Partial<Record<string, Awaited<ReturnType<ToolRead>>>> = {}): ToolRead => async (source) =>
  over[source.id] ?? { ok: true, rows: source.kind === "desk-files" ? source.files.map((f) => ({ id: `${f.repo}/${f.path}`, name: f.path.slice(f.path.lastIndexOf("/") + 1) })) : [] };

const parts = () => screen.getAllByTestId("tool-part").map((el) => `${el.dataset.part}:${el.dataset.state}`);

describe("agent-made tools", () => {
  test("an empty review queue and a file comparison draw through one renderer", async () => {
    const one = render(<ToolView spec={queue} read={read()} />);
    expect(await screen.findByRole("heading", { name: "검토 대기" })).toBeTruthy();
    expect(parts()).toEqual(["input:ready", "filter:ready", "list:empty"]);
    one.unmount();
    render(<ToolView spec={compare} read={read()} />);
    expect(await screen.findByRole("heading", { name: "믹스 비교" })).toBeTruthy();
    expect(parts()).toEqual(["preview:ready", "select:ready", "note:ready"]);
    expect(within(screen.getByTestId("tool-part", { exact: false }) as HTMLElement).getAllByText(/mix-\d\.wav/).length).toBe(3);
  });

  test("an unknown part and an unreadable source are different states", async () => {
    render(<ToolView spec={{ ...queue, parts: [...queue.parts, { part: "waveform", of: "q" }] }} read={read({ q: { ok: false, status: 403 } })} />);
    await screen.findByRole("heading", { name: "검토 대기" });
    expect(parts()).toEqual(["input:no-access", "filter:no-access", "list:no-access", "waveform:unsupported"]);
  });

  test("typed input survives a change of the tool's layout", async () => {
    const view = render(<ToolView spec={compare} read={read()} />);
    const note = await screen.findByRole("textbox");
    fireEvent.input(note, { target: { value: "2번 킥이 커요" } });
    view.rerender(<ToolView spec={{ ...compare, parts: [compare.parts[2], { part: "select", of: "m", one: true, hide: ["name"] }, compare.parts[0]] }} read={read()} />);
    expect((await screen.findByRole("textbox") as HTMLTextAreaElement).value).toBe("2번 킥이 커요");
  });
});
