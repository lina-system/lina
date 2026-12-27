import { act, cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, describe, expect, test, vi } from "vitest";
import type { AgentTalkHistory, TalkReferences, TalkRequest } from "../../client/src/api/client";
import { HttpSource } from "../../client/src/data/http-source";
import type { AgentTalkResult, ReadResult } from "../../client/src/data/source";
import { FIXTURE_PICTURE_TEXT, FIXTURE_REFERENCE, SYNTHETIC_WORK_FILES, SyntheticSource } from "./data/synthetic-source";
import { conversationOf } from "../../glasses/src/conversation";
import { keptLines } from "./screens/talk";
import { openApp, openGate, settle, typeText } from "./test/helpers";
import { W } from "../../client/src/words";

afterEach(async () => {
  await act(async () => cleanup());
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  document.body.innerHTML = "";
  localStorage.clear();
});

const png = (name = "a.png", size = 8) => new File([new Uint8Array(size)], name, { type: "image/png" });
const refused: AgentTalkResult = { ok: false, status: 429, code: null };

async function openTalk(source: SyntheticSource = new SyntheticSource({ now: Math.floor(Date.now() / 1000) })) {
  const view = await openApp("#/talk/ag-1", { source });
  const box = within(view.getByTestId("agent-talk"));
  const field = box.getByRole("textbox", { name: W.talkField }) as HTMLTextAreaElement;
  const previews = () => box.queryAllByTestId("attach-picture"), chips = () => box.queryAllByTestId("attach-chip"), options = () => box.queryAllByTestId("mention-option");
  const typeAt = (value: string, caret = value.length) => { typeText(field, value); field.setSelectionRange(caret, caret); fireEvent.keyUp(field); };
  const attach = async (...files: File[]) => { fireEvent.change(box.getByTestId("talk-picker"), { target: { files } }); await waitFor(() => expect(previews().length).toBeGreaterThan(0)); };
  const named = (labels: readonly string[]) => options().map((each) => each.textContent).every((label, at) => label === labels[at]) && options().length === labels.length;
  return { view, box, field, previews, chips, options, typeAt, attach, named, source };
}

const sentBodies = (source: SyntheticSource) => {
  const bodies: TalkRequest[] = [];
  const talk = source.agentTalk.bind(source);
  vi.spyOn(source, "agentTalk").mockImplementation((agent, body, signal) => { bodies.push(body); return talk(agent, body, signal); });
  return bodies;
};

test.each([false, true])("a paste identified by input remains one pasted block beside the owner's words (paste event: %s)", async (clipboard) => {
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), bodies = sentBodies(source);
  const { box, field } = await openTalk(source);
  const text = "Remove calendar";
  typeText(field, "Keep this");
  if (clipboard) fireEvent.paste(field, { clipboardData: { items: [], getData: () => text } });
  field.value += text;
  fireEvent.input(field, { inputType: "insertFromPaste", data: clipboard ? text : null });
  expect(field.value).toBe("Keep this");
  fireEvent.click(box.getByRole("button", { name: W.send }));
  await waitFor(() => expect(bodies).toHaveLength(1));
  expect(bodies[0].parts).toEqual([{ type: "text", text: "Keep this" }, { type: "pasted", text, source: "clipboard" }]);
});

describe("pictures in the write field", () => {
  test("the picker, a paste and a drop each add a preview with a named remove button, and remove takes it away", async () => {
    const { box, field, previews, attach } = await openTalk();
    expect(box.getByRole("button", { name: W.talkAttachFile })).toBeTruthy();
    expect(box.queryByTestId("attach-row")).toBeNull();

    await attach(png("picked.png"));
    expect(previews()).toHaveLength(1);

    const pasted = png("pasted.png");
    const kept = fireEvent.paste(field, { clipboardData: { items: [{ kind: "file", type: "image/png", getAsFile: () => pasted }], getData: () => "" } });
    expect(kept).toBe(false);
    await waitFor(() => expect(previews()).toHaveLength(2));

    fireEvent.drop(field.closest(".talk-form")!, { dataTransfer: { types: ["Files"], files: [png("dropped.png"), new File(["x"], "notes.txt", { type: "text/plain" })] } });
    await waitFor(() => expect(previews()).toHaveLength(3));

    expect(previews().map((each) => within(each).getByRole("img").getAttribute("alt"))).toEqual([W.talkPictureNo(1), W.talkPictureNo(2), W.talkPictureNo(3)]);
    fireEvent.click(box.getByRole("button", { name: W.talkRemovePicture(2) }));
    expect(previews()).toHaveLength(2);
    fireEvent.click(box.getByRole("button", { name: W.talkRemovePicture(1) }));
    fireEvent.click(box.getByRole("button", { name: W.talkRemovePicture(1) }));
    expect(previews()).toHaveLength(0);
    fireEvent.click(box.getByRole("button", { name: W.talkRemoveReference("notes.txt") }));
    expect(box.queryByTestId("attach-row")).toBeNull();
  });

  test("a paste of text is attached as a removable pasted block and sent as a pasted part, and a picture over the core's 20 MiB is refused with a line", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), bodies = sentBodies(source);
    const { box, field, previews, attach } = await openTalk(source);
    const kept = fireEvent.paste(field, { clipboardData: { items: [{ kind: "string", type: "text/plain", getAsFile: () => null }], getData: () => "Quoted vendor mail\nSecond line" } });
    expect(kept).toBe(false);
    expect(previews()).toHaveLength(0);
    expect(box.getAllByTestId("attach-pasted").map((each) => each.textContent)).toEqual(["Quoted vendor mail"]);

    fireEvent.click(box.getByRole("button", { name: W.talkRemoveReference("Quoted vendor mail") }));
    expect(box.queryByTestId("attach-pasted")).toBeNull();
    expect(box.queryByTestId("attach-row")).toBeNull();

    fireEvent.paste(field, { clipboardData: { items: [{ kind: "string", type: "text/plain", getAsFile: () => null }], getData: () => "Pasted excerpt" } });
    fireEvent.click(box.getByRole("button", { name: W.send }));
    await waitFor(() => expect(bodies).toHaveLength(1));
    expect(bodies[0].parts).toEqual([{ type: "pasted", text: "Pasted excerpt", source: "clipboard" }]);
    const mine = box.getAllByTestId("talk-mine").at(-1)!;
    expect(within(mine).getByTestId("talk-chip").textContent).toBe("Pasted excerpt");
    expect(box.queryByTestId("attach-row")).toBeNull();

    await attach(png("one.png", 9 * 1024 * 1024));
    fireEvent.change(box.getByTestId("talk-picker"), { target: { files: [png("two.png", 9 * 1024 * 1024)] } });
    await waitFor(() => expect(box.getByTestId("write-error").textContent).toBe(W.talkPicturesTooLarge));
    expect(previews()).toHaveLength(1);
  });

  test("a send while a picture is still being read waits for it: the message goes out with the picture, not without it", async () => {
    const reads: (() => void)[] = [];
    class SlowReader {
      result: string | null = null; onload: (() => void) | null = null; onerror: (() => void) | null = null; error = null;
      readAsDataURL() { reads.push(() => { this.result = "data:image/png;base64,AAAA"; this.onload?.(); }); }
    }
    vi.stubGlobal("FileReader", SlowReader);
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), bodies = sentBodies(source);
    const { box, field, previews } = await openTalk(source);
    typeText(field, "이 사진이에요");
    fireEvent.change(box.getByTestId("talk-picker"), { target: { files: [png("slow.png")] } });
    await waitFor(() => expect(reads).toHaveLength(1));
    fireEvent.click(box.getByRole("button", { name: W.send }));
    await act(async () => { await settle(); });
    expect(bodies).toHaveLength(0);
    expect(field.value).toBe("이 사진이에요");

    await act(async () => { reads[0](); await settle(); });
    await waitFor(() => expect(bodies).toHaveLength(1));
    expect(bodies[0].parts.map((part) => part.type)).toEqual(["text", "image"]);
    expect(field.value).toBe("");
    expect(previews()).toHaveLength(0);
  });

  test("send is enabled by a picture alone, and posts the text, then the pictures, then the references", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), bodies = sentBodies(source);
    const { box, field, attach, typeAt, options } = await openTalk(source);
    const send = box.getByRole("button", { name: W.send }) as HTMLButtonElement;
    expect(send.disabled).toBe(true);
    await attach(png("first.png"));
    expect(send.disabled).toBe(false);
    await attach(png("second.png"));

    typeAt("@doc");
    await waitFor(() => expect(options().length).toBeGreaterThan(0));
    fireEvent.click(options()[0]);
    typeText(field, "이것 좀 봐 주세요");
    fireEvent.click(send);
    await waitFor(() => expect(bodies).toHaveLength(1));

    const [{ parts }] = bodies;
    expect(parts.map((part) => part.type)).toEqual(["text", "image", "image", "reference"]);
    expect(parts[0]).toEqual({ type: "text", text: "이것 좀 봐 주세요" });
    expect(parts[1]).toMatchObject({ type: "image", url: expect.stringMatching(/^data:image\/png;base64,/) });
    expect(parts[3]).toEqual({ type: "reference", kind: "file", target: SYNTHETIC_WORK_FILES.filter((path) => path.includes("doc"))[0] });
    expect(JSON.stringify(bodies[0])).not.toContain("@");
    expect(field.value).toBe("");
    expect(box.queryByTestId("attach-row")).toBeNull();
  });

  test("a message of pictures alone is sent without a text part, and shows its pictures in the thread before the core answers", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), bodies: TalkRequest[] = [], gate = openGate(), talk = source.agentTalk.bind(source);
    vi.spyOn(source, "agentTalk").mockImplementation(async (agent, body, signal) => { bodies.push(body); await gate.promise; return talk(agent, body, signal); });
    const { box, attach, typeAt, options } = await openTalk(source);
    await attach(png());
    typeAt("@README");
    await waitFor(() => expect(options()).toHaveLength(1));
    fireEvent.click(options()[0]);
    fireEvent.click(box.getByRole("button", { name: W.send }));

    await waitFor(() => expect(bodies).toHaveLength(1));
    expect(bodies[0].parts.map((part) => part.type)).toEqual(["image", "reference"]);
    const mine = box.getAllByTestId("talk-mine").at(-1)!;
    expect(mine.getAttribute("data-state")).toBe("sending");
    expect(within(mine).getByTestId("talk-picture").getAttribute("src")).toMatch(/^data:image\/png;base64,/);
    expect(within(mine).getByTestId("talk-chip").textContent).toBe("README.md");
    gate.open();
  });
});

describe("files in the write field", () => {
  const csv = () => new File(["day,sum\n월,3\n"], "합계.csv", { type: "text/csv" }), pdf = () => new File(["%PDF-1.4"], "contract.pdf", { type: "application/pdf" });

  test("a chosen, a dropped and a pasted file each show as a chip and go out as file parts between the pictures and the references", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), bodies = sentBodies(source);
    const { box, field, attach, typeAt, options } = await openTalk(source);
    const files = () => box.queryAllByTestId("attach-file").map((each) => each.textContent);
    expect((box.getByTestId("talk-picker") as HTMLInputElement).accept).toBe("");

    fireEvent.change(box.getByTestId("talk-picker"), { target: { files: [csv()] } });
    await waitFor(() => expect(files()).toEqual(["합계.csv"]));
    fireEvent.drop(field.closest(".talk-form")!, { dataTransfer: { types: ["Files"], files: [pdf()] } });
    await waitFor(() => expect(files()).toEqual(["합계.csv", "contract.pdf"]));
    const pasted = new File([], "empty.log");
    expect(fireEvent.paste(field, { clipboardData: { items: [{ kind: "file", type: "", getAsFile: () => pasted }], getData: () => "" } })).toBe(false);
    await waitFor(() => expect(files()).toEqual(["합계.csv", "contract.pdf", "empty.log"]));
    await attach(png());
    typeAt("@README");
    await waitFor(() => expect(options()).toHaveLength(1));
    fireEvent.click(options()[0]);

    fireEvent.click(box.getByRole("button", { name: W.send }));
    await waitFor(() => expect(bodies).toHaveLength(1));
    expect(bodies[0].parts).toEqual([
      { type: "image", url: expect.stringMatching(/^data:image\/png;base64,/) },
      { type: "file", name: "합계.csv", media_type: "text/csv", data: Buffer.from("day,sum\n월,3\n").toString("base64") },
      { type: "file", name: "contract.pdf", media_type: "application/pdf", data: Buffer.from("%PDF-1.4").toString("base64") },
      { type: "file", name: "empty.log", media_type: "application/octet-stream", data: "" },
      { type: "reference", kind: "file", target: "README.md" },
    ]);
    const mine = box.getAllByTestId("talk-mine").at(-1)!;
    expect(within(mine).getAllByTestId("talk-chip").map((each) => each.textContent)).toEqual(["합계.csv", "contract.pdf", "empty.log", "README.md"]);
    expect(box.queryByTestId("attach-row")).toBeNull();
  });

  test("a file above the core's limit, one that cannot be read and one that no longer fits are each refused with a line, and what fits stays", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    vi.spyOn(source, "talkFileLimit").mockResolvedValue(2 * 1024 * 1024);
    const read = FileReader.prototype.readAsDataURL;
    vi.spyOn(FileReader.prototype, "readAsDataURL").mockImplementation(function (this: FileReader, blob) {
      if ((blob as File).name === "folder") this.onerror?.(new ProgressEvent("error") as ProgressEvent<FileReader>);
      else read.call(this, blob);
    });
    const { box, field } = await openTalk(source);
    const files = () => box.queryAllByTestId("attach-file").map((each) => each.textContent), line = () => box.getByTestId("write-error").textContent;
    const drop = (...dropped: File[]) => fireEvent.drop(field.closest(".talk-form")!, { dataTransfer: { types: ["Files"], files: dropped } });

    drop(new File([new Uint8Array(2 * 1024 * 1024 + 1)], "big.zip"), csv());
    await waitFor(() => expect(line()).toBe(W.talkFileTooLarge("big.zip", 2)));
    expect(files()).toEqual(["합계.csv"]);
    drop(new File([], "folder"));
    await waitFor(() => expect(line()).toBe(W.readFailed("folder")));
    expect(files()).toEqual(["합계.csv"]);

    vi.spyOn(source, "talkFileLimit").mockResolvedValue(null);
    drop(pdf());
    await waitFor(() => expect(line()).toBe(W.readFailed("contract.pdf")));
    expect(files()).toEqual(["합계.csv"]);

    vi.spyOn(source, "talkFileLimit").mockResolvedValue(16 * 1024 * 1024);
    drop(new File([new Uint8Array(14 * 1024 * 1024)], "most.bin"), pdf());
    await waitFor(() => expect(files()).toEqual(["합계.csv", "most.bin", "contract.pdf"]));
    fireEvent.change(box.getByTestId("talk-picker"), { target: { files: [new File([new Uint8Array(1024 * 1024)], "more.bin")] } });
    await waitFor(() => expect(line()).toBe(W.talkAttachedTooLarge));
    expect(files()).toEqual(["합계.csv", "most.bin", "contract.pdf"]);
  });

  test("a send that waits for a file does not go out when that file is refused", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), bodies = sentBodies(source), limit = openGate();
    vi.spyOn(source, "talkFileLimit").mockImplementation(async () => { await limit.promise; return 1; });
    const { box, field } = await openTalk(source);
    typeText(field, "이 표 봐 주세요");
    fireEvent.change(box.getByTestId("talk-picker"), { target: { files: [csv()] } });
    fireEvent.click(box.getByRole("button", { name: W.send }));
    limit.open();
    await waitFor(() => expect(box.getByTestId("write-error").textContent).toContain("합계.csv"));
    await act(async () => { await settle(); });
    expect(bodies).toHaveLength(0);
    expect(field.value).toBe("이 표 봐 주세요");
  });

  test("a core that finds too much text in the files gives the draft back with the reason in the person's words", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    vi.spyOn(source, "agentTalk").mockResolvedValue({ ok: false, status: 413, code: "references_too_large", message: "the references and files hold too many tokens" });
    const { box } = await openTalk(source);
    fireEvent.change(box.getByTestId("talk-picker"), { target: { files: [csv()] } });
    await waitFor(() => expect(box.queryAllByTestId("attach-file")).toHaveLength(1));
    fireEvent.click(box.getByRole("button", { name: W.send }));
    await waitFor(() => expect(box.getByTestId("write-error").textContent).toBe(W.talkFilesTooLong));
    expect(box.queryAllByTestId("attach-file")).toHaveLength(1);
  });

  test("the limit for one file is the one the core publishes, 8 MiB for a core that does not, and unknown when the read fails", async () => {
    const answers = [Response.json({ pointer_threshold: 1024 * 1024 }), new Response(null, { status: 404 }), new Response(null, { status: 500 })], asked: string[] = [];
    const source = new HttpSource("web", { token: () => "t", fetch: async (url: RequestInfo | URL) => { asked.push(String(url)); return answers.shift()!; } });
    expect(await source.talkFileLimit()).toBe(1024 * 1024);
    expect(await source.talkFileLimit()).toBe(8 * 1024 * 1024);
    expect(await source.talkFileLimit()).toBeNull();
    expect(new Set(asked)).toEqual(new Set(["/api/lina/large-files"]));
  });
});

describe("@ in the write field", () => {
  test("lists what the source gives for what follows the @, offers an address, and choosing adds a chip and takes the @word out", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    const asked = vi.spyOn(source, "talkReferences");
    const { box, field, chips, options, typeAt, named } = await openTalk(source);

    typeAt("본 것 @");
    await waitFor(() => expect(options()).toHaveLength(SYNTHETIC_WORK_FILES.length));
    expect(asked).toHaveBeenLastCalledWith("ag-1", "", expect.anything());
    typeAt("본 것 @release");
    await waitFor(() => expect(asked).toHaveBeenLastCalledWith("ag-1", "release", expect.anything()));
    await waitFor(() => expect(named([FIXTURE_REFERENCE])).toBe(true));

    typeAt("@https://example.com/a");
    await waitFor(() => expect(options().map((each) => each.textContent)).toEqual(["https://example.com/a"]));
    expect(asked).not.toHaveBeenCalledWith("ag-1", "https://example.com/a", expect.anything());
    fireEvent.click(options()[0]);
    expect(chips().map((each) => each.textContent)).toEqual(["https://example.com/a"]);
    expect(field.value).toBe("");
    expect(box.queryByTestId("mention-list")).toBeNull();

    typeAt("앞 @rel 뒤", 6);
    await waitFor(() => expect(named([FIXTURE_REFERENCE])).toBe(true));
    fireEvent.click(options()[0]);
    expect(chips().map((each) => each.textContent)).toEqual(["https://example.com/a", FIXTURE_REFERENCE]);
    expect(field.value).toBe("앞 뒤");
    expect(box.getByRole("button", { name: W.talkRemoveReference(FIXTURE_REFERENCE) })).toBeTruthy();
    fireEvent.click(box.getByRole("button", { name: W.talkRemoveReference(FIXTURE_REFERENCE) }));
    expect(chips()).toHaveLength(1);
  });

  test("the arrow keys, Enter and Escape work the list, and Enter does not send while it is open", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), bodies = sentBodies(source);
    const { box, field, chips, options, typeAt } = await openTalk(source);
    typeAt("@s");
    await waitFor(() => expect(options().length).toBeGreaterThan(1));
    expect(options()[0].getAttribute("aria-selected")).toBe("true");
    fireEvent.keyDown(field, { key: "ArrowDown" });
    expect(options()[1].getAttribute("aria-selected")).toBe("true");
    fireEvent.keyDown(field, { key: "ArrowUp" });
    fireEvent.keyDown(field, { key: "ArrowUp" });
    expect(options().at(-1)!.getAttribute("aria-selected")).toBe("true");
    const last = options().at(-1)!.textContent;
    fireEvent.keyDown(field, { key: "Enter" });
    expect(chips().map((each) => each.textContent)).toEqual([last]);
    expect(bodies).toHaveLength(0);

    typeAt("@s");
    await waitFor(() => expect(options().length).toBeGreaterThan(1));
    fireEvent.keyDown(field, { key: "Escape" });
    expect(box.queryByTestId("mention-list")).toBeNull();
    expect(field.value).toBe("@s");
  });

  test("a Hangul composition is not cut by the list: Enter that ends it chooses nothing, and the list follows the finished word", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    const asked = vi.spyOn(source, "talkReferences");
    const { box, field, chips, options } = await openTalk(source);
    field.value = "@"; field.setSelectionRange(1, 1);
    fireEvent.input(field);
    await waitFor(() => expect(options().length).toBeGreaterThan(0));

    fireEvent.compositionStart(field);
    field.value = "@릴";
    fireEvent.input(field, { isComposing: true });
    fireEvent.keyDown(field, { key: "Enter", isComposing: true, keyCode: 229 });
    expect(chips()).toHaveLength(0);
    expect(box.queryByTestId("mention-list")).not.toBeNull();
    field.setSelectionRange(2, 2);
    fireEvent.compositionEnd(field);
    await waitFor(() => expect(asked).toHaveBeenLastCalledWith("ag-1", "릴", expect.anything()));
  });

  test("the list of an earlier word is not offered for a new word: Enter right after the change names nothing", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    const answers = new Map<string, (files: string[]) => void>();
    vi.spyOn(source, "talkReferences").mockImplementation((_agent, q) => new Promise<ReadResult<TalkReferences>>((resolve) => {
      answers.set(q, (files) => resolve({ kind: "data", data: { files: files.map((path) => ({ path })) }, at: 0 }));
    }));
    const { field, chips, options, typeAt, named } = await openTalk(source);
    typeAt("@read");
    await waitFor(() => expect(answers.has("read")).toBe(true));
    await act(async () => { answers.get("read")!(["README.md", "docs/read-me-first.md"]); await settle(); });
    await waitFor(() => expect(named(["README.md", "docs/read-me-first.md"])).toBe(true));

    // One more letter: what still fits the word stays while the core is asked again.
    typeAt("@readm");
    expect(named(["README.md"])).toBe(true);

    typeAt("@deploy");
    expect(options()).toHaveLength(0);
    fireEvent.keyDown(field, { key: "Enter" });
    expect(chips()).toHaveLength(0);
  });

  test("a late answer of an older query does not replace the list of a newer one", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    const answers = new Map<string, (files: string[]) => void>();
    vi.spyOn(source, "talkReferences").mockImplementation((_agent, q) => new Promise<ReadResult<TalkReferences>>((resolve) => {
      answers.set(q, (files) => resolve({ kind: "data", data: { files: files.map((path) => ({ path })) }, at: 0 }));
    }));
    const { typeAt, named } = await openTalk(source);
    typeAt("@a");
    await waitFor(() => expect(answers.has("a")).toBe(true));
    typeAt("@ab");
    await waitFor(() => expect(answers.has("ab")).toBe(true));
    await act(async () => { answers.get("ab")!(["newer/ab.md"]); await settle(); });
    await waitFor(() => expect(named(["newer/ab.md"])).toBe(true));
    await act(async () => { answers.get("a")!(["older/a.md", "older/b.md"]); await settle(); });
    expect(named(["newer/ab.md"])).toBe(true);
  });
});

describe("a refused send and what is attached meanwhile", () => {
  test("the text and the attachments come back into the empty field, and the core's refusal reads as before", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000), talk: "busy" });
    const { box, field, previews, chips, attach, typeAt, options } = await openTalk(source);
    await attach(png());
    typeAt("@README");
    await waitFor(() => expect(options()).toHaveLength(1));
    fireEvent.click(options()[0]);
    typeText(field, "다시 보내 주세요");
    fireEvent.click(box.getByRole("button", { name: W.send }));
    await waitFor(() => expect(box.getByTestId("write-error").textContent).toBe(W.talkBusy));
    expect(field.value).toBe("다시 보내 주세요");
    expect(previews()).toHaveLength(1);
    expect(chips().map((each) => each.textContent)).toEqual(["README.md"]);
    expect(box.queryAllByTestId("talk-mine").some((each) => each.textContent?.includes("다시 보내 주세요"))).toBe(false);
  });

  test("while a send is pending what is typed and attached next is kept, and a refusal then restores nothing over it", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), gate = openGate();
    vi.spyOn(source, "agentTalk").mockImplementation(async () => { await gate.promise; return refused; });
    const { box, field, previews, attach } = await openTalk(source);
    await attach(png("first.png"));
    typeText(field, "먼저 보낸 글");
    fireEvent.click(box.getByRole("button", { name: W.send }));
    await waitFor(() => expect(previews()).toHaveLength(0));
    expect(field.value).toBe("");

    typeText(field, "다음 글");
    await attach(png("next.png"));
    gate.open();
    await waitFor(() => expect(box.getByTestId("write-error").textContent).toBe(W.talkBusy));
    expect(field.value).toBe("다음 글");
    expect(previews()).toHaveLength(1);
  });
});

describe("a sent message's pictures and references in the thread", () => {
  test("a history message with text and parts shows its text, its pictures through talkImage and its chips", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000), attached: true });
    const image = vi.spyOn(source, "talkImage");
    const { box } = await openTalk(source);
    await waitFor(() => expect(box.getAllByTestId("talk-mine").length).toBeGreaterThan(1));
    const mine = box.getAllByTestId("talk-mine").find((each) => each.textContent?.includes(FIXTURE_PICTURE_TEXT))!;
    expect(mine.textContent).toContain(FIXTURE_PICTURE_TEXT);
    await waitFor(() => expect(within(mine).getByTestId("talk-picture").getAttribute("src")).toMatch(/^data:image\//));
    expect(image).toHaveBeenCalledWith("ag-1", "seed-ag-1-attached", 0, expect.anything());
    expect(within(mine).getByTestId("talk-chip").textContent).toBe(FIXTURE_REFERENCE);
  });

  test("a picture the core cannot serve shows a named placeholder and not a broken image", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000), attached: true });
    vi.spyOn(source, "talkImage").mockResolvedValue({ ok: false, status: 404 });
    const { box } = await openTalk(source);
    await waitFor(() => expect(box.getByRole("img", { name: W.talkPictureFailed })).toBeTruthy());
    expect(box.queryByTestId("talk-picture")).toBeNull();
  });

  test("keptLines shows the typed text and not the content, and leaves a forwarded row as it was", () => {
    const row = (over: Partial<AgentTalkHistory["messages"][number]>): AgentTalkHistory["messages"][number] => ({ id: "m1", role: "user", content: "[LINA app]\n본문\n[참고 파일 내용]", timestamp: 1, ...over });
    const lines = keptLines({ agent: "ag-1", session_id: "s", messages: [
      row({ text: "본문", parts: [{ type: "screen_capture" }, { type: "file", name: "a.txt", media_type: "text/plain", size: 3 }, { type: "image" }] }),
      row({ id: "m2", text: "" , parts: [{ type: "image" }] }),
      row({ id: "m3", content: "> 전달", forwarded: [{ from: "민", date: null, text: "안녕" }] }),
      row({ id: "m4" }),
    ] });
    expect(lines.map((line) => line.text)).toEqual(["본문", "", W.forwardedFrom("민") + "\n안녕", "본문\n[참고 파일 내용]"]);
    expect(lines[0].attached).toEqual([{ kind: "kept-picture", message: "m1", position: 0 }, { kind: "file", name: "a.txt" }, { kind: "kept-picture", message: "m1", position: 1 }]);
    expect(lines[2].attached).toBeUndefined();
    expect(lines[3].attached).toBeUndefined();
  });

  test("the glasses show the typed text of a message that has it", () => {
    const history: AgentTalkHistory = { agent: "ag-1", session_id: "s", messages: [{ id: "m1", role: "user", content: "[LINA app]\n본문\n[참고 파일 내용]", text: "본문", parts: [{ type: "image" }], timestamp: 1 }] };
    expect(conversationOf(history, []).lines).toEqual([{ mine: true, text: "본문" }]);
  });
});
