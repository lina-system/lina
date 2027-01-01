import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import type { TalkSource } from "../../client/src/api/client";
import { Store } from "../../client/src/data/store";
import { W } from "../../client/src/words";
import { App } from "./app";
import { SYNTHETIC_SOURCE, SyntheticSource } from "./data/synthetic-source";
import { navigate, type Route } from "./router";
import { holdReads, openApp, openGate, setWide, settle, signedIn, typeText } from "./test/helpers";

afterEach(async () => {
  await act(async () => cleanup());
  vi.restoreAllMocks();
  document.body.innerHTML = "";
  localStorage.clear();
  sessionStorage.clear();
});

const GOAL = "릴리스 노트 정리", TEXT = "금요일 일정을 다시 봐 주세요";
const A = { name: "talk", id: "ag-1" } as const, B = { name: "talk", id: "ag-2" } as const, THREAD = { name: "thread", agent: "ag-1", id: "G1" } as const;
const chat = () => within(screen.getByTestId("agent-talk"));
const field = () => screen.getByRole("textbox", { name: chat().queryByTestId("talk-quote") ? W.talkQuoteQuestion : W.talkField }) as HTMLTextAreaElement;
const sendButton = () => chat().getByRole("button", { name: W.send }) as HTMLButtonElement;
const go = async (route: Route) => {
  await act(async () => { navigate(route); await settle(); });
  if (route.name === "talk") await waitFor(() => expect(screen.getByTestId("agent-talk").getAttribute("aria-label")).toBe(`${route.id === "ag-1" ? "Pesk" : "Mirel"} ${W.talk}`));
};
const select = (start: number, end: number, area = field()) => { area.setSelectionRange(start, end); fireEvent.select(area); };
const selected = (area = field()) => [area.selectionStart, area.selectionEnd];
const pick = (...files: File[]) => fireEvent.change(chat().getByTestId("talk-picker"), { target: { files } });
const paste = (text: string) => fireEvent.paste(field(), { clipboardData: { getData: () => text, items: [], types: ["text/plain"] } });
const chooseGoal = async () => { fireEvent.click(await chat().findByRole("button", { name: W.quoteGoal(GOAL) })); await chat().findByTestId("talk-target"); };
const openPicker = async () => { fireEvent.click(chat().getByTestId("talk-quote-open")); await chat().findAllByTestId("talk-quote-option"); };
const quote = async ({ title, origin }: TalkSource = SYNTHETIC_SOURCE) => { await openPicker(); fireEvent.click(chat().getByRole("button", { name: W.talkQuoteOption(title, origin) })); };

async function open(source = new SyntheticSource({ todoList: true })) {
  const toGoal = vi.spyOn(source, "talk"), toAgent = vi.spyOn(source, "agentTalk"), view = await openApp("#/talk/ag-1", { source });
  return { source, toGoal, toAgent, view };
}

test("each agent's draft comes back with its own selection and attachments after another agent, a goal and a report, and no address holds its words", async () => {
  await open();
  typeText(field(), TEXT); select(4, 7);
  pick(new File([new Uint8Array(8)], "a.png", { type: "image/png" }));
  await chat().findByTestId("attach-picture");
  await go(B);
  expect(field().value).toBe("");
  typeText(field(), "둘째 에이전트의 글"); select(2, 2);
  const seen: string[] = [window.location.href];
  for (const route of [THREAD, { name: "report", id: "r-1" }, { name: "todos" }] as const) { await go(route); seen.push(window.location.href); }
  await go(A);
  expect(field().value).toBe(TEXT);
  expect(selected()).toEqual([4, 7]);
  expect(chat().getAllByTestId("attach-picture")).toHaveLength(1);
  await go(B);
  expect(field().value).toBe("둘째 에이전트의 글");
  expect(selected()).toEqual([2, 2]);
  expect(chat().queryByTestId("attach-picture")).toBeNull();
  seen.push(window.location.href);
  expect(decodeURIComponent(seen.join())).not.toMatch(/일정|둘째|a\.png|data:/);
});

test("a goal's own field gives its selection back", async () => {
  await open();
  await go(THREAD);
  const own = async () => within(await screen.findByTestId("goal-thread")).findByRole("textbox") as Promise<HTMLTextAreaElement>;
  typeText(await own(), TEXT); select(1, 3, await own());
  await go(A);
  await go(THREAD);
  expect((await own()).value).toBe(TEXT);
  expect(selected(await own())).toEqual([1, 3]);
});

test("a draft for a goal comes back with that goal, waits until the goals were read again, and goes to it once", async () => {
  const { source, toGoal, toAgent } = await open();
  await chooseGoal();
  typeText(field(), TEXT);
  await go(B);
  const held = holdReads(source, "items");
  await go(A);
  expect(chat().getByTestId("talk-target").textContent).toContain(GOAL);
  fireEvent.keyDown(field(), { key: "Enter" });
  expect(sendButton().disabled).toBe(true);
  await act(async () => { held.open(); await settle(); });
  await waitFor(() => expect(sendButton().disabled).toBe(false));
  expect(toGoal).not.toHaveBeenCalled();
  fireEvent.click(sendButton());
  await waitFor(() => expect(toGoal).toHaveBeenCalledTimes(1));
  expect([toGoal.mock.calls[0][0], toGoal.mock.calls[0][1].expected_agent, toGoal.mock.calls[0][1].parts]).toEqual(["G1", "ag-1", [{ type: "text", text: TEXT }]]);
  expect(toAgent).not.toHaveBeenCalled();
});

test("a refused token keeps a goal's draft and its goal for the same sign-in, and sends nothing by itself", async () => {
  const core = new SyntheticSource({ todoList: true }), toGoal = vi.spyOn(core, "talk"), toAgent = vi.spyOn(core, "agentTalk");
  const { store } = await openApp("#/talk/ag-1", { source: signedIn(core) });
  await chooseGoal();
  typeText(field(), TEXT); select(2, 5);
  await act(async () => store.credentialRefused());
  fireEvent.input(await screen.findByLabelText(W.appToken), { target: { value: "token-a" } });
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: W.enter })); });
  await screen.findByTestId("agent-talk");
  expect(field().value).toBe(TEXT);
  expect(selected()).toEqual([2, 5]);
  await waitFor(() => expect(chat().getByTestId("talk-target").textContent).toContain(GOAL));
  expect(toGoal).not.toHaveBeenCalled();
  expect(toAgent).not.toHaveBeenCalled();
});

test("a saved page withdrawn while another agent was open loses its preview and keeps the question", async () => {
  const { source, toAgent } = await open();
  await quote();
  typeText(field(), TEXT);
  await go(B);
  source.revokeSource("ag-1", SYNTHETIC_SOURCE.reference);
  await go(A);
  expect((await chat().findByTestId("talk-quote-gone")).textContent).toBe(W.talkQuoteGone);
  expect(chat().queryByTestId("talk-quote-excerpt")).toBeNull();
  expect(field().value).toBe(TEXT);
  expect(sendButton().disabled).toBe(true);
  expect(toAgent).not.toHaveBeenCalled();
});

test("a saved page that a full list does not show keeps its preview", async () => {
  const { source } = await open();
  await quote();
  typeText(field(), TEXT);
  await go(B);
  const listed = vi.spyOn(source, "talkSources").mockResolvedValue({ kind: "data", at: 0, data: Array.from({ length: 12 }, (_, n) => ({ ...SYNTHETIC_SOURCE, reference: `newer-${n}` })) });
  await go(A);
  expect(listed).toHaveBeenCalled();
  expect(chat().getByTestId("talk-quote-excerpt")).toBeTruthy();
  expect(sendButton().disabled).toBe(false);
});

test("source A, then B, then A leaves one quote, and cancel gives the earlier draft back with its cursor and the focus", async () => {
  const { source, toAgent } = await open(), other: TalkSource = { ...SYNTHETIC_SOURCE, reference: "src-b", title: "Second page", origin: "https://example.test/second" };
  vi.spyOn(source, "talkSources").mockResolvedValue({ kind: "data", at: 0, data: [SYNTHETIC_SOURCE, other] });
  typeText(field(), TEXT); select(3, 6);
  await quote();
  typeText(field(), "내 질문");
  await quote(other);
  expect(chat().getByTestId("talk-quote-title").textContent).toBe(other.title);
  await quote();
  expect(chat().getAllByTestId("talk-quote")).toHaveLength(1);
  expect(chat().getByTestId("talk-quote-title").textContent).toBe(SYNTHETIC_SOURCE.title);
  expect(field().value).toBe("내 질문");
  fireEvent.click(chat().getByTestId("talk-quote-cancel"));
  expect(field().value).toBe(TEXT);
  expect(selected()).toEqual([3, 6]);
  await waitFor(() => expect(document.activeElement).toBe(field()));
  expect(toAgent).not.toHaveBeenCalled();
});

test("a file read while its chat was left joins what was attached since, and never another agent's draft", async () => {
  const { source } = await open(), gate = openGate();
  vi.spyOn(source, "talkFileLimit").mockImplementation(async () => { await gate.promise; return 1_000_000; });
  pick(new File(["x"], "plan.txt", { type: "text/plain" }));
  await go(B);
  typeText(field(), "둘째 에이전트의 글");
  await go(A);
  paste("붙여 넣은 글");
  await waitFor(() => expect(chat().getByText("붙여 넣은 글")).toBeTruthy());
  await act(async () => { gate.open(); await settle(); });
  await waitFor(() => expect(chat().getByText("plan.txt")).toBeTruthy());
  expect(chat().getByText("붙여 넣은 글")).toBeTruthy();
  await go(B);
  expect(chat().queryByText("plan.txt")).toBeNull();
});

test("a send that waits for a file does not go out once the message answers something else", async () => {
  const { source, toAgent } = await open(), gate = openGate();
  vi.spyOn(source, "talkFileLimit").mockImplementation(async () => { await gate.promise; return 1_000_000; });
  const replyButtons = await chat().findAllByRole("button", { name: W.talkReply });
  typeText(field(), TEXT);
  pick(new File(["x"], "plan.txt", { type: "text/plain" }));
  fireEvent.keyDown(field(), { key: "Enter" });
  fireEvent.click(replyButtons[0]);
  await act(async () => { gate.open(); await settle(); });
  await waitFor(() => expect(chat().getByText("plan.txt")).toBeTruthy());
  // A send that waited goes out from an effect, which runs up to 100 ms after the draw.
  await act(() => new Promise<void>((done) => { setTimeout(done, 150); }));
  expect(toAgent).not.toHaveBeenCalled();
  expect(field().value).toBe(TEXT);
  fireEvent.click(sendButton());
  await waitFor(() => expect(toAgent).toHaveBeenCalledTimes(1));
  expect(toAgent.mock.calls[0][1].reply_to).toBeTruthy();
});

test("a reply names its author and leads back to the message, and taking it back keeps the words", async () => {
  await open();
  typeText(field(), TEXT);
  fireEvent.click((await chat().findAllByRole("button", { name: W.talkReply }))[0]);
  const line = within(chat().getByTestId("talk-reply-to"));
  expect(chat().getByTestId("talk-reply-to").textContent).toContain("Pesk");
  fireEvent.click(line.getByRole("button", { name: new RegExp(W.replyOriginal) }));
  expect(document.activeElement?.getAttribute("data-testid")).toBe("talk-reply");
  fireEvent.click(line.getByRole("button", { name: W.cancelReply }));
  expect(chat().queryByTestId("talk-reply-to")).toBeNull();
  expect(field().value).toBe(TEXT);
  await waitFor(() => expect(document.activeElement).toBe(field()));
});

test("Escape in the field closes the open picker before the panel beside the chat, and the change of goal is said", async () => {
  await open();
  fireEvent.click(screen.getByTestId("talk-panel"));
  await waitFor(() => expect(screen.getByTestId("talk-panel").getAttribute("aria-pressed")).toBe("true"));
  for (const [opener, list] of [["talk-quote-open", "talk-quote-picker"], ["choose-goal", "goal-options"]]) {
    fireEvent.click(chat().getByTestId(opener));
    await chat().findByTestId(list);
    field().focus();
    fireEvent.keyDown(field(), { key: "Escape", isComposing: true });
    expect(chat().getByTestId(list)).toBeTruthy();
    fireEvent.keyDown(field(), { key: "Escape" });
    await waitFor(() => expect(chat().queryByTestId(list)).toBeNull());
    expect(screen.getByTestId("talk-panel").getAttribute("aria-pressed")).toBe("true");
  }
  const said = () => screen.getByTestId("talk-destination").textContent;
  expect(said()).toBe("");
  await chooseGoal();
  expect(said()).toContain(GOAL);
  fireEvent.click(chat().getByRole("button", { name: W.clearTalkTarget }));
  expect(said()).toBe(W.talkFieldTo("Pesk"));
});

test("two devices with one core keep a draft each, and each opens its own", async () => {
  const core = new SyntheticSource({ todoList: true }), texts = ["첫 기기의 글", "둘째 기기의 글"];
  setWide();
  window.history.replaceState(null, "", "/app/#/talk/ag-1");
  const devices = texts.map(() => render(<App store={new Store(signedIn(core))} />, { container: document.body.appendChild(document.createElement("div")) as HTMLElement }));
  const fields = async () => Promise.all(devices.map(async ({ container }) => await within(container as HTMLElement).findByRole("textbox", { name: W.talkField }) as HTMLTextAreaElement));
  for (const [at, area] of (await fields()).entries()) typeText(area, texts[at]);
  await act(async () => { navigate(B); await settle(); });
  await waitFor(async () => expect((await fields()).map((area) => area.value)).toEqual(["", ""]));
  await act(async () => { navigate(A); await settle(); });
  await waitFor(async () => expect((await fields()).map((area) => area.value)).toEqual(texts));
});
