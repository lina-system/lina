import { act, fireEvent, render, waitFor, within } from "@testing-library/preact";
import { expect, test, vi } from "vitest";
import { App } from "./app";
import { SyntheticSource, syntheticAgentTalkFrames } from "./data/synthetic-source";
import { Store } from "./data/store";
import type { AgentTalkEvent } from "./api/client";
import { navigate } from "./router";

// lina-app#162: the live hub lists 9 agents and a gateway that does not answer holds each history read about 30 s. A
// browser keeps 6 connections to one host, so the rows' reads all at once left none for the change stream and the
// store: the head read 갱신 지연 until they gave up. The rows read at most 2 at a time; the open window does not wait.
class HeldHistory extends SyntheticSource {
  readonly out = new Map<string, number>();
  readonly started: string[] = [];
  most = 0;
  private readonly held: (() => void)[] = [];

  constructor() {
    super({ now: Math.floor(Date.now() / 1000) });
    const agents = this.scene.agents.agents;
    for (let index = agents.length; index < 9; index += 1) agents.push({ id: `ag-${index + 1}`, name: `에이전트${index + 1}`, specialty: "", color: null, model: null, reasoning_effort: null });
  }

  override async agentTalkHistory(agent: string) {
    this.started.push(agent);
    this.out.set(agent, (this.out.get(agent) ?? 0) + 1);
    this.most = Math.max(this.most, [...this.out.values()].reduce((sum, count) => sum + count, 0));
    await new Promise<void>((resolve) => this.held.push(resolve));
    this.out.set(agent, this.out.get(agent)! - 1);
    return super.agentTalkHistory(agent);
  }

  release(): void {
    this.held.shift()?.();
  }
}

function open(hash: string, wide: boolean, source: SyntheticSource) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: wide, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", `/app/${hash}`);
  return render(<App store={new Store(source)} />);
}

test("the agent rows read their histories at most 2 at a time and every row still gets its line (lina-app#162)", async () => {
  const source = new HeldHistory();
  // A screen with the sidebar and no chat window, whose own read would not queue.
  const view = open("#/todos", true, source);
  await waitFor(() => expect(view.getAllByTestId(/^nav-talk-/)).toHaveLength(9));
  await waitFor(() => expect(source.started).toHaveLength(2));
  await new Promise((resolve) => setTimeout(resolve, 50));
  expect(source.started).toHaveLength(2);
  for (let answered = 0; answered < 9; answered += 1) {
    source.release();
    const seen = Math.min(9, answered + 3);
    await waitFor(() => expect(source.started).toHaveLength(seen));
  }
  expect(source.most).toBe(2);
  expect(new Set(source.started).size).toBe(9);
  expect(view.getAllByTestId("talk-preview")).toHaveLength(1);
  expect(view.getByTestId("nav-talk-0").querySelector("[data-testid=talk-preview]")?.textContent).toBe("변경 목록을 모으는 중이에요. 배포 순서는 답을 기다려요.");
});

// lina-app#190, #485: while a reply streamed, the agent's row read whatever the core held mid-turn. The open chat's row
// reads the last message its window has shown: the owner's message until the reply shows, then the reply's first line.
class HeldReply extends SyntheticSource {
  private release: () => void = () => undefined;
  private cut = false;
  private sent = "";
  private reply = "";
  private readonly held = new Promise<void>((resolve) => (this.release = resolve));

  constructor() {
    super({ now: Math.floor(Date.now() / 1000) });
  }

  /** History reads begun, and those not yet taken in by whoever asked. */
  started = 0;
  pending = 0;

  override agentTalkHistory(agent: string) {
    this.started += 1;
    this.pending += 1;
    const read = this.history(agent);
    // The reader's own handler is queued after this one, so the count drops once it has run.
    void read.then(() => queueMicrotask(() => (this.pending -= 1)));
    return read;
  }

  /** The core mid-turn: the owner's message is the conversation's last one; once the reply ends, the reply is. */
  private async history(agent: string) {
    const result = await super.agentTalkHistory(agent);
    const at = Date.now() / 1000;
    if (this.sent && result.kind === "data") result.data.messages.push({ id: `user-${agent}-${at}`, role: "user", content: this.sent, timestamp: at });
    if (this.reply && result.kind === "data") result.data.messages.push({ id: `reply-${agent}-${at}`, role: "assistant", content: this.reply, timestamp: at });
    return result;
  }

  override async agentTalk(agent: string, body: { message: string }) {
    const source = this;
    source.sent = body.message;
    async function* held() {
      let first = true;
      for (const event of syntheticAgentTalkFrames(agent, body.message, Date.now() / 1000)) {
        if (event.event === "assistant.completed") source.reply = event.data.content;
        yield event;
        if (!first || event.event !== "assistant.delta") continue;
        first = false;
        await source.held;
        if (source.cut) throw new Error("stream cut");
      }
    }
    return { ok: true as const, events: held() };
  }

  finish(cut = false): void {
    this.cut = cut;
    this.release();
  }
}

async function sendHeld(wide: boolean) {
  const source = new HeldReply();
  const view = open("#/talk/ag-1", wide, source);
  const talk = within(await waitFor(() => view.getByTestId("agent-talk")));
  const field = (await waitFor(() => talk.getByRole("textbox", { name: "메시지" }))) as HTMLTextAreaElement;
  field.value = "하나 더 알려 주세요";
  fireEvent.input(field);
  fireEvent.keyDown(field, { key: "Enter" });
  // The reply is streaming: its bubble shows the typing dots until its text is complete (lina-app#464).
  await waitFor(() => expect(talk.getAllByTestId("talk-reply").at(-1)!.querySelector("[data-testid=talk-live]")).toBeTruthy());
  // On a phone the rows are in the sidebar the menu opens.
  if (!wide) {
    view.getByRole("button", { name: "메뉴" }).click();
    await waitFor(() => expect(view.getByTestId("sidebar")).toBeTruthy());
  }
  const preview = () => view.getByTestId("nav-talk-0").querySelector("[data-testid=talk-preview]")?.textContent;
  return { source, preview, view };
}

test.each([
  ["1280", true],
  ["390", false],
])("at %s the open chat's row reads the owner's message while its reply streams, then the reply's first line (lina-app#190, #485)", async (_width, wide) => {
  const { source, preview } = await sendHeld(wide);
  await waitFor(() => expect(preview()).toBe("하나 더 알려 주세요"));
  source.finish();
  await waitFor(() => expect(preview()).toBe("네, 보고 있어요. 지금 하는 일을 정리해서 바로 알려 드릴게요."), { timeout: 3_000 });
});

test.each([
  ["1280", true],
  ["390", false],
])("at %s a reply that breaks off leaves on the open chat's row the words its window shows (lina-app#190, #485)", async (_width, wide) => {
  const { source, preview, view } = await sendHeld(wide);
  await waitFor(() => expect(preview()).toBe("하나 더 알려 주세요"));
  source.finish(true);
  const talk = within(view.getByTestId("agent-talk"));
  await waitFor(() => expect(talk.getAllByTestId("talk-reply").at(-1)!.textContent?.trim()).toBe("네, 보고 있어요."));
  const last = () => [...view.getByTestId("agent-talk").querySelectorAll("[data-testid=talk-mine], [data-testid=talk-reply]")].at(-1)?.textContent?.trim();
  await waitFor(() => expect(preview()).toBe(last()));
});

// lina-app#423: a row that read the history mid-turn found the owner's message running and held the agent going. The
// page's turn left its outbox once the reply was read, and the row read 답하는 중 until the next change. The reply the
// window shows moves the row.
test.each([
  ["1280", true],
  ["390", false],
])("at %s the end of a turn moves a row that read the history mid-turn to the reply (lina-app#423)", async (_width, wide) => {
  // The core's history: the owner's message running until the reply, under the ids the stream gave.
  class RunningHistory extends HeldReply {
    readonly ids = new Map<string, string>();
    /** Reads that answer late, in the order they start: the core answers one read after another that began later. */
    late: number[] = [];
    override async agentTalk(agent: string, body: { message: string }) {
      const talk = await super.agentTalk(agent, body);
      const ids = this.ids;
      async function* named(): AsyncGenerator<AgentTalkEvent> {
        for await (const event of talk.events) {
          if (event.event === "talk.started" && event.data.message_id) ids.set("user", event.data.message_id);
          if (event.event === "message.started") ids.set("assistant", event.data.message.id);
          yield event;
        }
      }
      return { ok: true as const, events: named() };
    }
    override agentTalkHistory(agent: string) {
      const wait = this.late.shift() ?? 0;
      return super.agentTalkHistory(agent).then(async (result) => {
        await new Promise((resolve) => setTimeout(resolve, wait));
        if (agent !== "ag-1" || result.kind !== "data") return result;
        const messages = result.data.messages;
        const last = messages.at(-1);
        if (last?.role === "user") messages[messages.length - 1] = { ...last, id: this.ids.get("user") ?? last.id, state: "running" };
        else if (last?.role === "assistant" && messages.at(-2)?.role === "user") {
          messages[messages.length - 2] = { ...messages.at(-2)!, id: this.ids.get("user") ?? messages.at(-2)!.id, state: "complete" };
          messages[messages.length - 1] = { ...last, id: this.ids.get("assistant") ?? last.id };
        }
        return result;
      });
    }
  }
  const source = new RunningHistory();
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: wide, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", "/app/#/talk/ag-1");
  const store = new Store(source);
  const view = render(<App store={store} />);
  const talk = within(await waitFor(() => view.getByTestId("agent-talk")));
  const field = (await waitFor(() => talk.getByRole("textbox", { name: "메시지" }))) as HTMLTextAreaElement;
  field.value = "하나 더 알려 주세요";
  fireEvent.input(field);
  fireEvent.keyDown(field, { key: "Enter" });
  await waitFor(() => expect(talk.getAllByTestId("talk-reply").at(-1)!.querySelector("[data-testid=talk-live]")).toBeTruthy());
  if (!wide) view.getByRole("button", { name: "메뉴" }).click();
  const preview = () => view.getByTestId("nav-talk-0").querySelector("[data-testid=talk-preview]")?.textContent;
  // The core's change event mid-turn: the row reads the history, which holds the owner's message running.
  store.talkChanged(["ag-1"]);
  await new Promise((resolve) => setTimeout(resolve, 100));
  expect(preview()).toBe("하나 더 알려 주세요");
  // Another change mid-turn whose reads answer after the reply: the reply's line is newer, and the row drops its read.
  source.late = [300, 300];
  const before = source.started;
  store.talkChanged(["ag-1"]);
  await waitFor(() => expect(source.started).toBe(before + 2));
  source.finish();
  await waitFor(() => expect(talk.getAllByTestId("talk-reply").at(-1)!.textContent).toContain("알려 드릴게요."), { timeout: 3_000 });
  await new Promise((resolve) => setTimeout(resolve, 500));
  expect(preview()).toBe("네, 보고 있어요. 지금 하는 일을 정리해서 바로 알려 드릴게요.");
});

test.each([
  ["1280", true],
  ["390", false],
])("at %s the open chat's row reads the owner's message while a send waits for the core (lina-app#190, #485)", async (_width, wide) => {
  class Unanswered extends SyntheticSource {
    override async agentTalk(_agent: string, _body: { message: string }, _signal?: AbortSignal) {
      return new Promise<never>(() => undefined);
    }
  }
  const view = open("#/talk/ag-1", wide, new Unanswered({ now: Math.floor(Date.now() / 1000) }));
  const talk = within(await waitFor(() => view.getByTestId("agent-talk")));
  const field = (await waitFor(() => talk.getByRole("textbox", { name: "메시지" }))) as HTMLTextAreaElement;
  field.value = "하나 더 알려 주세요";
  fireEvent.input(field);
  fireEvent.keyDown(field, { key: "Enter" });
  await waitFor(() => expect(talk.getAllByTestId("talk-mine").at(-1)!.getAttribute("data-state")).toBe("sending"));
  if (!wide) view.getByRole("button", { name: "메뉴" }).click();
  const preview = () => view.getByTestId("nav-talk-0")?.querySelector("[data-testid=talk-preview]")?.textContent;
  await waitFor(() => expect(preview()).toBe("하나 더 알려 주세요"));
});

// lina-app#190: a row that reads the history while a turn sent from another device goes found the owner's message
// last, the core holding it before the reply: the row read the owner's own words until the reply ended. It reads the
// agent's last message. A row whose agent has said nothing draws no preview.
test.each([
  ["1280", true],
  ["390", false],
])("at %s a row read while another device's turn goes reads the agent's last message, not the owner's (lina-app#190)", async (_width, wide) => {
  class OtherDeviceTurn extends SyntheticSource {
    override async agentTalkHistory(agent: string) {
      const result = await super.agentTalkHistory(agent);
      if (result.kind === "data") result.data.messages.push({ id: "other-device", role: "user", content: "다른 기기에서 보낸 말", timestamp: Date.now() / 1000 });
      return result;
    }
  }
  const view = open("#/talk/ag-3", wide, new OtherDeviceTurn({ now: Math.floor(Date.now() / 1000) }));
  if (!wide) view.getByRole("button", { name: "메뉴" }).click();
  const preview = (index: number) => view.getByTestId(`nav-talk-${index}`).querySelector("[data-testid=talk-preview]")?.textContent;
  await waitFor(() => expect(preview(0)).toBe("변경 목록을 모으는 중이에요. 배포 순서는 답을 기다려요."));
  expect(preview(1)).toBeUndefined();
});

test("the open window reads its history at once, not behind the rows' reads (lina-app#162)", async () => {
  const source = new HeldHistory();
  const view = open("#/talk", true, source);
  await waitFor(() => expect(view.getAllByTestId(/^nav-talk-/)).toHaveLength(9));
  await waitFor(() => expect(source.started.length).toBeGreaterThanOrEqual(2));
  const before = source.started.filter((agent) => agent === "ag-9").length;
  (view.getByTestId("nav-talk-8").querySelector("a") as HTMLAnchorElement).click();
  await waitFor(() => expect(view.getByTestId("talk-loading")).toBeTruthy());
  await waitFor(() => expect(source.started.filter((agent) => agent === "ag-9")).toHaveLength(before + 1));
});

// lina-app#485: a refused first message leaves no bubble, and the open chat's row reads what its window shows: nothing.
test("a refused first message of an empty conversation leaves its row with no line", async () => {
  class Refusing extends SyntheticSource {
    override async agentTalk(_agent: string, _body: { message: string }, _signal?: AbortSignal) {
      return { ok: false as const, status: 503, code: null };
    }
  }
  const view = open("#/talk/ag-2", true, new Refusing({ now: Math.floor(Date.now() / 1000) }));
  const talk = within(await waitFor(() => view.getByTestId("agent-talk")));
  const row = () => view.getAllByTestId(/^nav-talk-/).find((each) => each.querySelector("a")?.getAttribute("href")?.endsWith("/ag-2"))!;
  const field = (await waitFor(() => talk.getByRole("textbox", { name: "메시지" }))) as HTMLTextAreaElement;
  field.value = "첫 메시지";
  fireEvent.input(field);
  fireEvent.keyDown(field, { key: "Enter" });
  await waitFor(() => expect(talk.getByTestId("write-error")).toBeTruthy());
  expect(talk.queryAllByTestId("talk-mine")).toHaveLength(0);
  expect(row().querySelector("[data-testid=talk-preview]")).toBeNull();
});

// lina-app#485: leaving the chat while a send waits shows the held message; a refusal after that puts the row back.
test("a send refused after its chat was left puts the row back to what it read before the send", async () => {
  let refuse: () => void = () => undefined;
  const gate = new Promise<void>((resolve) => (refuse = resolve));
  class Refusing extends SyntheticSource {
    override async agentTalk(_agent: string, _body: { message: string }, _signal?: AbortSignal) {
      await gate;
      return { ok: false as const, status: 503, code: null };
    }
  }
  const view = open("#/talk/ag-1", true, new Refusing({ now: Math.floor(Date.now() / 1000) }));
  const talk = within(await waitFor(() => view.getByTestId("agent-talk")));
  const preview = () => view.getByTestId("nav-talk-0").querySelector("[data-testid=talk-preview]")?.textContent;
  const before = "변경 목록을 모으는 중이에요. 배포 순서는 답을 기다려요.";
  await waitFor(() => expect(preview()).toBe(before));
  const field = (await waitFor(() => talk.getByRole("textbox", { name: "메시지" }))) as HTMLTextAreaElement;
  field.value = "보내지 못할 말";
  fireEvent.input(field);
  fireEvent.keyDown(field, { key: "Enter" });
  await waitFor(() => expect(preview()).toBe("보내지 못할 말"));
  act(() => navigate({ name: "talk", id: "ag-2" }));
  await waitFor(() => expect(view.queryByTestId("agent-talk")?.getAttribute("aria-label")).not.toContain("Pesk"));
  refuse();
  await waitFor(() => expect(preview()).toBe(before));
});
