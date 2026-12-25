import { evenHubEventFromJson, OsEventTypeList } from "@evenrealities/even_hub_sdk";
import { describe, expect, test } from "vitest";
import type { AgentTalkHistory, ChangeMessage, Item, Items } from "../../client/src/api/client";
import type { ChangeHandlers, ReadResult, Source } from "../../client/src/data/source";
import { approvalOf } from "../../web/src/fixtures/approvals";
import { makeGoal, makeTodo } from "../../web/src/test/helpers";
import { coreSource } from "./core";
import { Lens, type LensBridge } from "./lens";

const AGENTS = { agents: [{ id: "ag-1", name: "리나", specialty: "" }] };
const ITEMS: Items = { items: [] };
const HISTORY: AgentTalkHistory = { agent: "ag-1", session_id: "s", messages: [{ id: "m1", role: "assistant", content: "배포 순서를 정했어요.", timestamp: 1 }] };

const failed = { kind: "failed", offline: false, at: 0 } as const;
const data = <T,>(value: T): ReadResult<T> => ({ kind: "data", data: value, at: 0 });

/** A core whose reads answer from the queues given, one per read, and whose change stream the test drives. */
function core(items: ReadResult<Items>[], histories: ReadResult<AgentTalkHistory>[]) {
  const streams: ChangeHandlers[] = [];
  const source = {
    read: async (name: string, id?: string) => {
      if (name === "agents") return data(AGENTS);
      if (name === "settings") return { kind: "unchanged", at: 0 };
      if (id) return data(ITEMS);
      return items.shift() ?? { kind: "unchanged", at: 0 };
    },
    agentTalkHistory: async () => histories.shift() ?? failed,
    changes: (_since: string | null, handlers: ChangeHandlers) => {
      streams.push(handlers);
      return { close: () => {} };
    },
  } as unknown as Source;
  return { source, streams };
}

function glasses(source: Source) {
  const drawn: string[] = [];
  let touch: (event: unknown) => void = () => {};
  const bridge: LensBridge = {
    createStartUpPageContainer: async (page) => (drawn.push(page.textObject?.[0]?.content ?? ""), 0),
    rebuildPageContainer: async (page) => (drawn.push(page.textObject?.[0]?.content ?? ""), true),
    onEvenHubEvent: (callback) => ((touch = callback as typeof touch), () => {}),
  };
  const lens = new Lens(bridge, source, { setTimeout: (handler) => handler(), random: () => 0 });
  return { lens, drawn, touch: (event: unknown) => touch(event) };
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));
const batch = (cursor: string): ChangeMessage => ({ cursor, events: [] }) as unknown as ChangeMessage;

describe("a load that ends late", () => {
  test("does not draw over the snapshot a newer load drew", async () => {
    const held: ((value: ReadResult<AgentTalkHistory>) => void)[] = [];
    const streams: ChangeHandlers[] = [];
    const source = {
      read: async (name: string) => {
        if (name === "settings") return { kind: "unchanged", at: 0 };
        return data(name === "agents" ? AGENTS : ITEMS);
      },
      agentTalkHistory: () => new Promise<ReadResult<AgentTalkHistory>>((resolve) => held.push(resolve)),
      changes: (_since: string | null, handlers: ChangeHandlers) => {
        streams.push(handlers);
        return { close: () => {} };
      },
    } as unknown as Source;
    const { lens, drawn } = glasses(source);
    lens.start();
    await settle();
    streams[0].message(batch("c1"));
    await settle();
    const said = (content: string): AgentTalkHistory => ({ ...HISTORY, messages: [{ ...HISTORY.messages[0], content }] });
    held[1](data(said("새 답이에요.")));
    await settle();
    held[0](data(said("지난 답이에요.")));
    await settle();
    expect(drawn.at(-1)).toBe("새 답이에요.");
  });
});

describe("the lens recovers a failed read", () => {
  test("items read while the history failed are kept for the 304 that follows", async () => {
    // The first load reads the items (their ETag is now kept) but not the history; the next one is answered 304 for the items.
    const { source, streams } = core([data(ITEMS)], [failed, data(HISTORY)]);
    const { lens, drawn } = glasses(source);
    lens.start();
    await settle();
    streams[0].message(batch("c1"));
    await settle();
    expect(drawn.at(-1)).toBe("배포 순서를 정했어요.");
  });

  test("a reconnect reads again what failed, with no event in its replay", async () => {
    const { source, streams } = core([data(ITEMS)], [failed, failed, data(HISTORY)]);
    const { lens, drawn } = glasses(source);
    lens.start();
    await settle();
    streams[0].message(batch("c1"));
    await settle();
    streams[0].closed(false);
    streams[1].message(batch("c2"));
    await settle();
    expect(drawn.at(-1)).toBe("배포 순서를 정했어요.");
  });
});

describe("a press on an option", () => {
  const question = (id: string, title: string) => ({ id, kind: "todo", title, state: "waiting", on_person: true, todo: { accepts: { options: ["화요일", "목요일"], reason: null }, options: ["화요일", "목요일"] } });
  const asking = (id: string): AgentTalkHistory => ({ ...HISTORY, messages: [{ id: `card-${id}`, role: "assistant", content: "", timestamp: 1, ref: { kind: "item", id } }] });

  /** A core that holds each answer until the test settles it, and whose open question the test sets. */
  function asked() {
    const answers: { id: string; settle: (result: unknown) => void }[] = [];
    const log: string[] = [];
    const streams: ChangeHandlers[] = [];
    let open = "q1";
    const source = {
      read: async (name: string) => {
        if (name === "settings") return { kind: "unchanged", at: 0 };
        return data(name === "agents" ? AGENTS : { items: [question(open, open === "q1" ? "첫 질문" : "다음 질문")] });
      },
      agentTalkHistory: async () => (log.push("read"), data(asking(open))),
      answer: (id: string) => (log.push(`write ${id}`), new Promise((settle) => answers.push({ id, settle }))),
      changes: (_since: string | null, handlers: ChangeHandlers) => {
        streams.push(handlers);
        return { close: () => {} };
      },
    } as unknown as Source;
    let touch: (event: unknown) => void = () => {};
    const drawn: string[] = [];
    const bridge: LensBridge = {
      createStartUpPageContainer: async (page) => (drawn.push(page.textObject?.[0]?.content ?? ""), 0),
      rebuildPageContainer: async (page) => (drawn.push(page.textObject?.[0]?.content ?? ""), true),
      onEvenHubEvent: (callback) => ((touch = callback as typeof touch), () => {}),
    };
    const lens = new Lens(bridge, source, { setTimeout: (handler) => handler(), random: () => 0 });
    const press = () => touch({ listEvent: { containerID: 2, containerName: "options", currentSelectItemIndex: 0 } });
    return { lens, drawn, answers, log, streams, press, next: () => (open = "q2") };
  }

  test("sends one answer while the first is still on its way", async () => {
    const { lens, answers, press } = asked();
    lens.start();
    await settle();
    press();
    press();
    await settle();
    expect(answers.map((answer) => answer.id)).toEqual(["q1"]);
  });

  test.each([[409, "not_open"], [403, "not_owner_device"]])("a late refusal (%i) of a question no longer open draws nothing over the next one", async (status, detail) => {
    const { lens, drawn, answers, streams, press, next } = asked();
    lens.start();
    await settle();
    press();
    await settle();
    // Another device answered first: the stream says so, and the next question is drawn.
    next();
    streams[0].message(batch("c1"));
    await settle();
    expect(drawn.at(-1)).toBe("다음 질문");
    answers[0].settle({ ok: false, status, detail });
    await settle();
    expect(drawn.at(-1)).toBe("다음 질문");
  });

  test.each(["before", "after"])("a connection that failed %s the next question is drawn says nothing over it", async (when) => {
    const { lens, drawn, answers, streams, press, next } = asked();
    const fail = async () => {
      answers[0].settle({ ok: false, status: 409, code: "connection_unconfirmed", detail: "The connection is unconfirmed." });
      await settle();
    };
    lens.start();
    await settle();
    press();
    await settle();
    if (when === "before") {
      await fail();
      expect(drawn.at(-1)).toBe("The connection is unconfirmed.\n\n첫 질문");
    }
    next();
    streams[0].message(batch("c1"));
    await settle();
    if (when === "after") await fail();
    expect(drawn.at(-1)).toBe("다음 질문");
  });

  test("a reply lost after the next question is drawn is still read back before that question is answered", async () => {
    const { lens, answers, log, streams, press, next } = asked();
    lens.start();
    await settle();
    press();
    await settle();
    next();
    streams[0].message(batch("c1"));
    await settle();
    const before = log.length;
    answers[0].settle({ ok: false, status: 0, detail: null });
    await settle();
    press();
    await settle();
    expect(log.slice(before)).toEqual(["read", "write q2"]);
  });

  test("a reply that never arrives does not block a later press, which reads before it writes", async () => {
    const { lens, log, streams, press } = asked();
    lens.start();
    await settle();
    press();
    // The change stream reads while the answer is still out: that read says nothing about it.
    streams[0].message(batch("c1"));
    await settle();
    const before = log.length;
    press();
    await settle();
    expect(log.slice(before)).toEqual(["read"]);
    press();
    await settle();
    expect(log.slice(before)).toEqual(["read", "write q1"]);
  });
});

describe("a card whose item the core no longer lists (lina#1683)", () => {
  type Message = AgentTalkHistory["messages"][number];
  const RULE = "world/other-writable permissions";
  const said = (id: string, content: string): Message => ({ id, role: "assistant", content, timestamp: 1 });
  const card = (id: string, label?: string): Message => ({ ...said(`card-${id}`, ""), ref: { kind: "item", id }, ...(label ? { kind_label: label } : {}) });
  const wordsOf = (text: string) => ({ ...approvalOf("family-mail"), words: { ...approvalOf("family-mail").words, text } });
  const entry = (id: string, text: string, state: "open" | "unanswered" | "answered", answer: string | null): Message => ({
    ...said(id, RULE), role: "approval", words: wordsOf(text).words,
    question: { options: ["approve", "reject"], recommend: null, state, answer, answered_by: answer === null ? null : "person", answered_at: answer === null ? null : 1 },
  });
  const approval = (id: string, text: string, state: "waiting" | "done", answer: string | null = null) =>
    makeTodo({ id, title: RULE, state, on_person: state === "waiting", todo: { approval: wordsOf(text), options: ["approve", "reject"], answer } });

  /** A core as it serves items: one list of the open ones, one of the ended to-dos, and a read by id that counts as the person's view of the item. */
  async function open(items: Item[], messages: Message[], endedFails = false) {
    const streams: ChangeHandlers[] = [], viewed: string[] = [];
    const source = {
      read: async (name: string, id?: string) => {
        if (name === "settings") return { kind: "unchanged", at: 0 };
        if (name === "agents") return data(AGENTS);
        if (name === "items" && id === undefined) return data({ items: items.filter((item) => item.state !== "done") });
        if (name === "item") viewed.push(id!);
        if (endedFails) return failed;
        if (name === "items") return data({ items: items.filter((item) => item.state === "done" && item.kind === "todo") });
        const item = items.find((each) => each.id === id);
        return item ? data(item) : { kind: "missing", at: 0 };
      },
      agentTalkHistory: async () => data({ ...HISTORY, messages }),
      changes: (_since: string | null, handlers: ChangeHandlers) => (streams.push(handlers), { close: () => {} }),
    } as unknown as Source;
    const view = glasses(source);
    view.lens.start();
    await settle();
    return { ...view, streams, viewed };
  }

  test("a withdrawn approval keeps its own words and place while a later one of its rule waits", async () => {
    const { drawn, touch } = await open(
      [approval("a", "Open folder A", "done"), approval("b", "Open folder B", "waiting")],
      [card("a"), entry("c1", "Open folder A", "unanswered", null), said("m1", "First."), card("b"), entry("c2", "Open folder B", "open", null), said("m2", "Second.")],
    );
    touch({ listEvent: { eventType: OsEventTypeList.DOUBLE_CLICK_EVENT } });
    await settle();
    expect(drawn.at(-1)).toBe("결정 필요\n\nOpen folder A\n\nFirst.\n\nOpen folder B\n\nSecond.");
  });

  test.each([[true, "결정 필요\n\n"], [false, ""]])("the sign above the conversation says whether a question waits on the person (%s)", async (waits, sign) => {
    const { drawn, touch } = await open(
      [makeTodo({ id: "day", title: "Which day?", state: "waiting", on_person: waits, todo: { options: ["Monday", "Friday"], went_ahead: !waits } })],
      [card("day")],
    );
    expect(drawn.at(-1)).toBe("Which day?");
    touch({ listEvent: { eventType: OsEventTypeList.DOUBLE_CLICK_EVENT } });
    await settle();
    expect(drawn.at(-1)).toBe(`${sign}Which day?`);
  });

  test("an answered approval keeps its kind label", async () => {
    const { drawn } = await open([approval("a", "Open folder A", "done", "approve")], [card("a", "Do it"), entry("c1", "Open folder A", "answered", "approve")]);
    expect(drawn.at(-1)).toBe("Do it\nOpen folder A\n승인");
  });

  const day = (answer: string) => makeTodo({ id: "day", title: "Which day?", state: "done", on_person: false, todo: { options: ["Monday", "Friday"], answer } });

  test("shows the answer the core holds now; one the core does not know blocks nothing", async () => {
    const items: Item[] = [day("Monday")];
    const { drawn, streams } = await open(items, [card("day"), card("gone"), said("m1", "Noted.")]);
    expect(drawn.at(-1)).toBe("Which day?\nMonday\n\nNoted.");
    items[0] = day("Friday");
    streams[0].message({ cursor: "c1", events: [{ source: "goals", kind: "todo", id: "day", at: null }] });
    await settle();
    expect(drawn.at(-1)).toBe("Which day?\nFriday\n\nNoted.");
  });

  test("counts as viewed by nobody, so an ended goal keeps the notice of its end", async () => {
    const goal = makeGoal({ id: "goal", title: "Build a shelf", state: "done" });
    const { drawn, viewed } = await open([goal, day("Monday")], [card("goal"), card("day")]);
    expect(drawn.at(-1)).toBe("Which day?\nMonday");
    expect(viewed).toEqual([]);
  });

  test("costs only its own line while the ended to-dos cannot be read", async () => {
    const { drawn } = await open([day("Monday")], [card("day"), said("m1", "Newest words.")], true);
    expect(drawn.at(-1)).toBe("연결 끊김\n\nNewest words.");
  });

  test("a 304 that arrives late does not put the answer before a correction back", async () => {
    let answer = "Monday", tag = '"1"', hold = false;
    const held: (() => void)[] = [], streams: ChangeHandlers[] = [];
    const reply = (json: unknown, status = 200, etag?: string) => new Response(status === 304 ? null : JSON.stringify(json), { status, headers: etag ? { ETag: etag } : {} });
    const hub = (async (input: URL, init?: RequestInit) => {
      const { pathname, searchParams } = input;
      if (pathname.endsWith("/agents")) return reply(AGENTS);
      if (pathname.endsWith("/settings")) return reply({});
      if (pathname.endsWith("/talk")) return reply({ ...HISTORY, messages: [card("day")] });
      const one = pathname.endsWith("/goals/items/day");
      if (!one && !(searchParams.get("final") === "true" && searchParams.get("kind") === "todo")) return reply({ items: [] });
      if (new Headers(init?.headers).get("If-None-Match") !== tag) return reply(one ? day(answer) : { items: [day(answer)] }, 200, tag);
      if (hold) await new Promise<void>((settled) => held.push(settled));
      return reply(null, 304);
    }) as unknown as typeof fetch;
    const source = Object.assign(coreSource("https://core.test", hub), { changes: (_since: string | null, handlers: ChangeHandlers) => (streams.push(handlers), { close: () => {} }) });
    const { lens, drawn } = glasses(source);
    const changed = async (cursor: string, id: string) => {
      streams[0].message({ cursor, events: [{ source: "goals", kind: "todo", id, at: null }] });
      await settle();
    };
    lens.start();
    await settle();
    hold = true;
    await changed("c1", "day");
    expect(held).toHaveLength(1);
    hold = false;
    [answer, tag] = ["Friday", '"2"'];
    await changed("c2", "day");
    expect(drawn.at(-1)).toBe("Which day?\nFriday");
    held[0]();
    await settle();
    await changed("c3", "another");
    expect(drawn.at(-1)).toBe("Which day?\nFriday");
  });
});

describe("an answer whose acknowledgement is lost (lina#1683)", () => {
  type Core = { answer: string | null; reachable: boolean; endedFails?: boolean; held?: Promise<void>; afterOpen?: () => void };

  /** A core that holds one question, whose replies the test can lose before or after the answer is recorded. As the real one, it lists the question among the open items or among the ended to-dos. */
  function lossy(write: (core: Core, option: string) => unknown) {
    const core: Core = { answer: null, reachable: true }, sent: string[] = [], streams: ChangeHandlers[] = [];
    const item = () => ({ id: "q1", kind: "todo", title: "언제가 좋아요?", line: "", goal_id: null, state: core.answer === null ? "waiting" : "done", on_person: core.answer === null, todo: { accepts: { options: ["화요일", "목요일"], reason: null }, options: ["화요일", "목요일"], answer: core.answer } });
    const source = {
      read: async (name: string, id?: string) => {
        if (name === "settings") return { kind: "unchanged", at: 0 };
        if (name === "agents") return data(AGENTS);
        await core.held;
        if (!core.reachable || (id !== undefined && core.endedFails)) return failed;
        if (name === "item") return data(item());
        const listed = data({ items: (id === undefined) === (core.answer === null) ? [item()] : [] });
        if (id === undefined) core.afterOpen?.();
        return listed;
      },
      agentTalkHistory: async () => data({ ...HISTORY, messages: [{ id: "card-q1", role: "assistant", content: "", timestamp: 1, ref: { kind: "item", id: "q1" } }] }),
      answer: async (_id: string, body: { option: string }) => (sent.push(body.option), write(core, body.option)),
      changes: (_since: string | null, handlers: ChangeHandlers) => (streams.push(handlers), { close() {} }),
    } as unknown as Source;
    let touch: (event: unknown) => void = () => {};
    const drawn: string[] = [];
    const bridge: LensBridge = {
      createStartUpPageContainer: async (page) => (drawn.push(page.textObject?.[0]?.content ?? ""), 0),
      rebuildPageContainer: async (page) => (drawn.push(page.textObject?.[0]?.content ?? ""), true),
      onEvenHubEvent: (callback) => ((touch = callback as typeof touch), () => {}),
    };
    new Lens(bridge, source, { setTimeout: (handler) => handler(), random: () => 0 }).start();
    const press = async (index: number) => {
      touch({ listEvent: { containerID: 2, containerName: "options", currentSelectItemIndex: index } });
      await settle();
    };
    return { core, sent, drawn, press, streams, touch: (event: unknown) => touch(event) };
  }
  const LOST = { ok: false, status: 0, detail: null };

  test("shows the answer the core recorded once, and sends nothing again", async () => {
    const { sent, drawn, press } = lossy((core, option) => ((core.answer = option), LOST));
    await settle();
    await press(0);
    expect(drawn.at(-1)).toBe("언제가 좋아요?\n화요일");
    await press(0);
    expect(sent).toEqual(["화요일"]);
  });

  test.each([0, 409, 500])("while the core cannot be read after a reply of %i, a press reads before it writes, and an answer from the phone stands", async (status) => {
    const { core, sent, drawn, press } = lossy((held) => ((held.reachable = false), { ok: false, status, detail: null }));
    await settle();
    await press(0);
    await press(0);
    expect(sent).toEqual(["화요일"]);
    // The phone's answer reached the core first.
    core.answer = "목요일";
    core.reachable = true;
    await press(0);
    expect(sent).toEqual(["화요일"]);
    expect(drawn.at(-1)).toBe("언제가 좋아요?\n목요일");
  });

  test("an answer from the phone between the reads of the open and the ended to-dos is shown, and nothing is sent over it", async () => {
    const { core, sent, drawn, press } = lossy(() => LOST);
    await settle();
    core.afterOpen = () => (core.answer = "목요일");
    await press(0);
    expect(drawn.at(-1)).toBe("언제가 좋아요?\n목요일");
    await press(0);
    expect(sent).toEqual(["화요일"]);
  });

  test("a question that opened again waits, also while the ended to-dos cannot be read", async () => {
    const { core, drawn, press, streams } = lossy((held, option) => ((held.answer = option), { ok: true }));
    await settle();
    await press(0);
    expect(drawn.at(-1)).toBe("언제가 좋아요?\n화요일");
    [core.answer, core.endedFails] = [null, true];
    streams[0].message(batch("c1"));
    await settle();
    expect(drawn.at(-1)).toBe("연결 끊김\n\n언제가 좋아요?");
  });

  test("a reply that comes after a press gave it up asks for a new read before another answer", async () => {
    let reply: (result: unknown) => void = () => {};
    const { core, sent, press } = lossy(() => new Promise((resolve) => (reply = resolve)));
    await settle();
    await press(0);
    await press(0);
    core.reachable = false;
    reply(LOST);
    await settle();
    await press(0);
    expect(sent).toEqual(["화요일"]);
  });

  test.each(["connection_not_saved", "connection_unconfirmed", "connection_changed"])("a recorded approval whose connection failed (%s) says so until the person reads on", async (code) => {
    const { drawn, press, streams, touch } = lossy((core, option) => ((core.answer = option), { ok: false, status: 409, code, detail: "The connection could not be saved." }));
    await settle();
    await press(0);
    streams[0].message(batch("c1"));
    await settle();
    expect(drawn.at(-1)).toBe("The connection could not be saved.\n\n언제가 좋아요?\n화요일");
    touch({ textEvent: { eventType: OsEventTypeList.SCROLL_TOP_EVENT } });
    await settle();
    expect(drawn.at(-1)).toBe("언제가 좋아요?\n화요일");
  });

  test("an answer the core never got is sent by the next press, after the read", async () => {
    let lost = true;
    const { sent, drawn, press } = lossy((core, option) => (lost ? ((lost = false), LOST) : ((core.answer = option), { ok: true })));
    await settle();
    await press(0);
    expect(drawn.at(-1)).toContain("보내지 못함");
    await press(1);
    expect(sent).toEqual(["화요일", "목요일"]);
    expect(drawn.at(-1)).toBe("언제가 좋아요?\n목요일");
  });

  test("a refusal for this device stays on the lens with the question, and the core's answer elsewhere replaces it", async () => {
    const { core, drawn, press } = lossy(() => ({ ok: false, status: 403, detail: "소유자 기기에서만 답할 수 있어요." }));
    await settle();
    await press(0);
    expect(drawn.at(-1)).toContain("소유자 기기에서만 답할 수 있어요.");
    expect(drawn.at(-1)).toContain("언제가 좋아요?");
    expect(core.answer).toBeNull();
  });

  test("an accepted answer takes away the last one's failure at once, and a press before the read after it writes nothing", async () => {
    let lost = true;
    const { core, sent, drawn, press } = lossy((held, option) => {
      if (lost) return (lost = false), LOST;
      held.answer = option;
      held.held = new Promise(() => {});
      return { ok: true };
    });
    await settle();
    await press(0);
    expect(drawn.at(-1)).toBe("보내지 못함\n\n언제가 좋아요?");
    await press(1);
    expect(drawn.at(-1)).toBe("언제가 좋아요?");
    await press(0);
    expect(sent).toEqual(["화요일", "목요일"]);
    expect(core.answer).toBe("목요일");
  });

  test("a refusal outlives a read that was already running", async () => {
    let refuse: (result: unknown) => void = () => {}, release: () => void = () => {};
    const { core, drawn, press, streams } = lossy(() => new Promise((resolve) => (refuse = resolve)));
    await settle();
    await press(0);
    core.held = new Promise((resolve) => (release = resolve));
    streams[0].message(batch("c1"));
    await settle();
    refuse({ ok: false, status: 403, detail: "소유자 기기에서만 답할 수 있어요." });
    await settle();
    release();
    await settle();
    expect(drawn.at(-1)).toBe("소유자 기기에서만 답할 수 있어요.\n\n언제가 좋아요?");
  });

  test("an old item list that arrives late is not the read that follows the lost reply", async () => {
    const item = (answer: string | null) => makeTodo({ id: "q1", title: "언제가 좋아요?", state: answer ? "done" : "waiting", on_person: !answer, todo: { options: ["화요일", "목요일"], answer } });
    const reply = (json: unknown, status = 200, tag?: string) => new Response(status === 304 ? null : JSON.stringify(json), { status, headers: tag ? { ETag: tag } : {} });
    const writes: string[] = [], held: { tag: string | null; settle: (response: Response) => void }[] = [];
    let hold = false, historyFails = false, lose: () => void = () => {};
    const hub = (async (input: URL, init?: RequestInit) => {
      const { pathname } = input;
      if (init?.method === "POST") return writes.push(JSON.parse(String(init.body)).option), new Promise((_, reject) => (lose = () => reject(new Error("lost"))));
      if (pathname.endsWith("/agents")) return reply(AGENTS);
      if (pathname.endsWith("/settings")) return reply({});
      if (input.searchParams.has("final")) return reply({ items: writes.length ? [item("화요일")] : [] });
      if (!pathname.endsWith("/goals/items")) return historyFails ? reply({}, 500) : reply({ ...HISTORY, messages: [{ id: "card-q1", role: "assistant", content: "", timestamp: 1, ref: { kind: "item", id: "q1" } }] });
      if (hold) return new Promise((settle) => held.push({ tag: new Headers(init?.headers).get("If-None-Match"), settle }));
      return writes.length ? reply({ items: [] }, 200, '"2"') : reply({ items: [item(null)] });
    }) as unknown as typeof fetch;
    const streams: ChangeHandlers[] = [];
    const source = Object.assign(coreSource("https://core.test", hub), { changes: (_since: string | null, handlers: ChangeHandlers) => (streams.push(handlers), { close: () => {} }) });
    const { lens, drawn, touch } = glasses(source);
    const press = async () => {
      touch({ listEvent: { currentSelectItemIndex: 0 } });
      await settle();
    };
    lens.start();
    await settle();
    await press();
    hold = true;
    streams[0].message(batch("c1"));
    await settle();
    hold = false;
    historyFails = true;
    lose();
    await settle();
    hold = true;
    historyFails = false;
    await press();
    expect(held.map((request) => request.tag)).toEqual([null, '"2"']);
    held[0].settle(reply({ items: [item(null)] }, 200, '"1"'));
    await settle();
    held[1].settle(reply(null, 304));
    await settle();
    await press();
    expect(writes).toEqual(["화요일"]);
    expect(drawn.at(-1)).toBe("언제가 좋아요?\n화요일");
  });
});

describe("moving through the lens (lina#82)", () => {
  const PRESS = { sysEvent: {} }, DOUBLE = { sysEvent: { eventType: 3 } }, LIST = { listEvent: { containerID: 2, containerName: "options" } };
  const swipe = (eventType: 1 | 2) => ({ textEvent: { containerID: 1, containerName: "talk", eventType } });
  const said = ["하나", "둘", "셋"].map((content, at) => ({ id: `m${at}`, role: "assistant" as const, content, timestamp: at }));
  const upTo = (count: number) => said.slice(0, count).map((message) => message.content).join("\n\n");

  async function open(options: string[] = []) {
    const sent: string[] = [], streams: ChangeHandlers[] = [];
    const question = () => ({ id: "q1", kind: "todo", title: "언제가 좋아요?", line: "", goal_id: null, state: "waiting", on_person: true, todo: { accepts: { options, reason: null }, options } });
    const card = { id: "card-q1", role: "assistant", content: "", timestamp: 3, ref: { kind: "item", id: "q1" } };
    const source = {
      read: async (name: string) => (name === "settings" ? { kind: "unchanged", at: 0 } : data(name === "agents" ? AGENTS : { items: options.length ? [question()] : [] })),
      agentTalkHistory: async () => data({ ...HISTORY, messages: options.length ? [...said, card] : said }),
      answer: async (_id: string, body: { option: string }) => (sent.push(body.option), { ok: true }),
      changes: (_since: string | null, handlers: ChangeHandlers) => (streams.push(handlers), { close() {} }),
    } as unknown as Source;
    let touch: (event: unknown) => void = () => {};
    const pages: { text: string; options: readonly string[] }[] = [];
    /** What the glasses do with a page: `pages` holds only those they drew. */
    const glasses: { accept: () => boolean | Promise<boolean> } = { accept: () => true };
    const keep: LensBridge["rebuildPageContainer"] = async (page) => {
      const drawn = await glasses.accept();
      if (drawn) pages.push({ text: page.textObject?.[0]?.content ?? "", options: page.listObject?.[0]?.itemContainer?.itemName ?? [] });
      return drawn;
    };
    const bridge: LensBridge = {
      createStartUpPageContainer: async (page) => (await keep(page), 0),
      rebuildPageContainer: keep,
      onEvenHubEvent: (callback) => ((touch = callback as typeof touch), () => {}),
    };
    /** The lens's timers: they run at once, or wait for the test while `held`. */
    const timers = { held: false, waiting: [] as { ms: number; run: () => void }[] };
    new Lens(bridge, source, { setTimeout: (run, ms) => (timers.held ? timers.waiting.push({ ms, run }) : run()), random: () => 0 }).start();
    await settle();
    const after = async (event: unknown) => {
      touch(event);
      await settle();
      return pages.at(-1)!;
    };
    /** The agent asks while the lens is in use. */
    const ask = async (next: string[]) => {
      options = next;
      streams[0].message({ cursor: "c1", events: [{ source: "goals", kind: "todo", id: "q1", at: null }] });
      await settle();
      return pages.at(-1)!;
    };
    return { sent, after, ask, glasses, timers };
  }

  test("a double press goes one message back and from the first to the newest, and a press goes one forward", async () => {
    const { after } = await open();
    expect((await after(DOUBLE)).text).toBe(upTo(2));
    expect((await after(DOUBLE)).text).toBe(upTo(1));
    expect((await after(PRESS)).text).toBe(upTo(2));
    expect((await after(DOUBLE)).text).toBe(upTo(1));
    expect((await after(DOUBLE)).text).toBe(upTo(3));
  });

  test("a swipe the glasses report over text still moves one message", async () => {
    const { after } = await open();
    expect((await after(swipe(1))).text).toBe(upTo(2));
    expect((await after(swipe(2))).text).toBe(upTo(3));
  });

  test("while a question waits, a double press goes back, a press goes forward, and only a press at the newest message returns to the options", async () => {
    const { after } = await open(["화요일", "목요일"]);
    expect((await after(DOUBLE)).text).toBe(`결정 필요\n\n${upTo(3)}\n\n언제가 좋아요?`);
    expect((await after(DOUBLE)).text).toBe(`결정 필요\n\n${upTo(3)}`);
    expect(await after(PRESS)).toEqual({ text: `결정 필요\n\n${upTo(3)}\n\n언제가 좋아요?`, options: [] });
    expect((await after(PRESS)).options).toHaveLength(2);
  });

  test.each([
    ["on an older message", [DOUBLE, DOUBLE, PRESS], 2, 2],
    ["back at the newest", [DOUBLE, PRESS], 3, 0],
    ["by swipe", [swipe(1)], 2, 2],
  ])("a question that arrives while the person reads %s is announced, and is answered only after a press at the newest message opened its options", async (_where, gestures, shown, behind) => {
    const { sent, after, ask } = await open();
    for (const gesture of gestures) await after(gesture);
    const { text } = await ask(["화요일", "목요일"]);
    await after(LIST);
    expect(sent).toEqual([]);
    expect(text.startsWith(`결정 필요\n\n${upTo(shown)}`)).toBe(true);
    for (let press = 0; press < behind; press += 1) expect((await after(PRESS)).options).toEqual([]);
    expect((await after(PRESS)).options).toEqual(["화요일", "목요일"]);
    expect(sent).toEqual([]);
    await after(LIST);
    expect(sent).toEqual(["화요일"]);
  });

  test("options that a press opened take no answer until one second after the glasses drew them", async () => {
    const { sent, after, glasses, timers } = await open(["화요일", "목요일"]);
    await after(DOUBLE);
    timers.held = true;
    let drew: (drawn: boolean) => void = () => {};
    glasses.accept = () => new Promise((settled) => (drew = settled));
    await after(PRESS);
    expect(timers.waiting).toEqual([]);
    drew(true);
    await settle();
    expect((await after(LIST)).options).toEqual(["목요일", "화요일"]);
    expect(sent).toEqual([]);
    expect(timers.waiting.map((timer) => timer.ms)).toEqual([1000]);
    timers.waiting[0].run();
    await after(LIST);
    expect(sent).toEqual(["목요일"]);
  });

  test("the pause of options that were closed again does not end that of the ones opened next", async () => {
    const { sent, after, timers } = await open(["화요일", "목요일"]);
    timers.held = true;
    for (const gesture of [DOUBLE, PRESS, DOUBLE, PRESS]) await after(gesture);
    for (const timer of timers.waiting.slice(0, -1)) timer.run();
    await after(LIST);
    expect(sent).toEqual([]);
    timers.waiting.at(-1)!.run();
    await after(LIST);
    expect(sent).toEqual(["화요일"]);
  });

  test("options that open by themselves take an answer at once", async () => {
    const { sent, after, ask, timers } = await open();
    timers.held = true;
    expect((await ask(["화요일", "목요일"])).options).toHaveLength(2);
    await after(LIST);
    expect(sent).toEqual(["화요일"]);
  });

  test("while a redraw is on its way, a press on the list still drawn sends no other option", async () => {
    const { sent, after, glasses } = await open(["화요일", "목요일", "금요일"]);
    const held: ((drawn: boolean) => void)[] = [];
    glasses.accept = () => new Promise((settled) => held.push(settled));
    await after(DOUBLE);
    expect((await after(LIST)).options[0]).toBe("화요일");
    await after(LIST);
    expect(sent).toEqual([]);
    glasses.accept = () => true;
    for (const settled of held) settled(true);
    const { options } = await after(PRESS);
    await after(LIST);
    expect(sent).toEqual([options[0]]);
  });

  test("while other options are on their way, a press on the ones still drawn sends neither", async () => {
    const { sent, after, ask, glasses } = await open(["화요일", "목요일"]);
    const held: ((drawn: boolean) => void)[] = [];
    glasses.accept = () => new Promise((settled) => held.push(settled));
    await ask(["오전", "오후"]);
    await after(LIST);
    await ask(["서울", "부산"]);
    // The glasses drew the second list; the third is still on its way.
    held[0](true);
    await settle();
    expect((await after(LIST)).options).toEqual(["오전", "오후"]);
    expect(sent).toEqual([]);
    held[1](true);
    await settle();
    await after(LIST);
    expect(sent).toEqual(["서울"]);
  });

  test("a startup page the glasses refuse is created again at the next gesture", async () => {
    const calls: string[] = [];
    let touch: (event: unknown) => void = () => {};
    const bridge: LensBridge = {
      createStartUpPageContainer: async () => (calls.push("create"), calls.length === 1 ? 1 : 0),
      rebuildPageContainer: async () => (calls.push("rebuild"), true),
      onEvenHubEvent: (callback) => ((touch = callback as typeof touch), () => {}),
    };
    const source = { read: () => new Promise(() => {}), changes: () => ({ close() {} }) } as unknown as Source;
    new Lens(bridge, source).start();
    await settle();
    touch(PRESS);
    await settle();
    touch(PRESS);
    await settle();
    expect(calls).toEqual(["create", "create"]);
  });

  test("a gesture the SDK does not know answers nothing, and a press sent without a type answers", async () => {
    const { sent, after } = await open(["화요일", "목요일"]);
    await after(evenHubEventFromJson({ type: "listEvent", jsonData: { containerID: 2, eventType: 42 } }));
    await after(evenHubEventFromJson({ type: "listEvent", jsonData: { Container_ID: 2, Event_Type: 42 } }));
    expect(sent).toEqual([]);
    await after(evenHubEventFromJson({ type: "listEvent", jsonData: { containerID: 2 } }));
    expect(sent).toEqual(["화요일"]);
  });

  test("a page the glasses refuse is sent again at the next gesture, and until then no press answers from it", async () => {
    const { sent, after, glasses } = await open(["화요일", "목요일", "금요일"]);
    glasses.accept = () => false;
    await after(DOUBLE);
    expect((await after(LIST)).options[0]).toBe("화요일");
    await after(LIST);
    expect(sent).toEqual([]);
    glasses.accept = () => true;
    expect((await after(LIST)).options).toEqual([]);
    glasses.accept = () => false;
    await after(PRESS);
    glasses.accept = () => true;
    const { options } = await after(PRESS);
    expect(options).toHaveLength(3);
    await after(LIST);
    expect(sent).toEqual([options[0]]);
  });

  test("every option can be sent with the highlight left on the first row, and the row pressed is the option sent", async () => {
    const days = ["화요일", "목요일", "금요일"];
    for (const [turns, day] of days.entries()) {
      const { sent, after } = await open(days);
      for (let turn = 0; turn < turns; turn += 1) {
        await after(DOUBLE);
        expect((await after(PRESS)).options[0]).toBe(days[turn + 1]);
      }
      await after({ listEvent: { containerID: 2, containerName: "options" } });
      expect(sent).toEqual([day]);
    }
    const { sent, after } = await open(days);
    await after(DOUBLE);
    const { options } = await after(PRESS);
    await after({ listEvent: { containerID: 2, containerName: "options", currentSelectItemIndex: 2 } });
    expect(sent).toEqual([options[2]]);
  });
});

describe("the glasses client's source", () => {
  /** Taps the choice at `index` on `question`, and gives what went out to the core. */
  async function tapped(question: { id: string }, index: number) {
    const answers: { path: string; client: string | null; body: unknown }[] = [];
    const reply = (json: unknown, status = 200) => new Response(JSON.stringify(json), { status, headers: { "Content-Type": "application/json" } });
    const card = { id: "card-q1", role: "assistant", content: "", timestamp: 1, ref: { kind: "item", id: question.id } };
    const hub = (async (input: URL, init?: RequestInit) => {
      const { pathname } = input;
      if (init?.method === "POST" && pathname.endsWith("/answer")) {
        answers.push({ path: pathname, client: new Headers(init.headers).get("X-Lina-Client"), body: JSON.parse(String(init.body)) });
        return reply({ items: [] });
      }
      if (pathname.endsWith("/events/ticket")) return reply({}, 401);
      if (pathname.endsWith("/agents")) return reply(AGENTS);
      if (pathname.endsWith("/settings")) return reply({});
      if (pathname.endsWith("/goals/items")) return reply({ items: [question] });
      return reply({ ...HISTORY, messages: [card] });
    }) as unknown as typeof fetch;
    let touch: (event: unknown) => void = () => {};
    const bridge: LensBridge = {
      createStartUpPageContainer: async () => 0,
      rebuildPageContainer: async () => true,
      onEvenHubEvent: (callback) => ((touch = callback as typeof touch), () => {}),
    };
    new Lens(bridge, coreSource("https://core.test", hub), { setTimeout: (handler) => handler(), random: () => 0 }).start();
    await settle();
    touch({ listEvent: { containerID: 2, containerName: "options", currentSelectItemIndex: index } });
    await settle();
    return answers;
  }

  test("a tap on an option goes out as the glasses client", async () => {
    const question = { id: "q1", kind: "todo", title: "언제가 좋아요?", state: "waiting", on_person: true, todo: { accepts: { options: ["화요일", "목요일"], reason: null }, options: ["화요일", "목요일"] } };
    expect(await tapped(question, 1)).toEqual([{ path: "/api/lina/goals/items/q1/answer", client: "glasses", body: { option: "목요일" } }]);
  });

  test("an approve names the request the lens drew", async () => {
    const approval = { ...approvalOf("family-mail"), revision: "shown-1" };
    const card = makeTodo({ id: "q1", todo: { approval, options: ["approve", "reject"] } });
    expect((await tapped(card, 1)).map((sent) => sent.body)).toEqual([{ option: "approve", revision: "shown-1" }]);
  });
});

test("an older history that arrives while a newer read is out does not come back with that read's 304 (lina#1683)", async () => {
  type Reply = { kind: "data"; data: AgentTalkHistory; at: number } | { kind: "unchanged"; at: number };
  const words = (content: string) => data({ ...HISTORY, messages: [{ id: "m1", role: "assistant" as const, content, timestamp: 1 }] }) as Reply;
  const streams: ChangeHandlers[] = [], held: ((reply: Reply) => void)[] = [];
  let next: Reply | null = words("First.");
  const source = {
    read: async (name: string) => (name === "agents" ? data(AGENTS) : name === "settings" ? data({}) : data({ items: [] })),
    agentTalkHistory: async () => next ?? new Promise<Reply>((resolve) => held.push(resolve)),
    changes: (_since: string | null, handlers: ChangeHandlers) => (streams.push(handlers), { close: () => {} }),
  } as unknown as Source;
  const { lens, drawn } = glasses(source);
  const read = async (cursor: string, reply: Reply | null) => {
    next = reply;
    streams[0].message({ cursor, events: [{ source: "talk", kind: "message", id: "m1", at: null }] });
    await settle();
  };
  lens.start();
  await settle();
  await read("c1", null);
  await read("c2", words("Newest."));
  expect(drawn.at(-1)).toBe("Newest.");
  await read("c3", null);
  expect(held).toHaveLength(2);
  held[0](words("Old."));
  await settle();
  held[1]({ kind: "unchanged", at: 0 });
  await settle();
  expect(drawn.at(-1)).toBe("Newest.");
  expect(drawn).not.toContain("Old.");
});

describe("the agent the settings name", () => {
  const agents = { agents: [{ id: "ag-1", name: "리나", specialty: "" }, { id: "ag-2", name: "민아", specialty: "" }] };

  function open(settings: { lina_agent?: string; person_name?: string }, role: "assistant" | "user" = "assistant") {
    const asked: string[] = [];
    const source = {
      read: async (name: string) => {
        if (name === "agents") return data(agents);
        if (name === "settings") return data(settings);
        return data(ITEMS);
      },
      agentTalkHistory: async (id: string) => {
        asked.push(id);
        const content = role === "user" ? "안녕" : id === "ag-2" ? "둘째 기록" : "첫째 기록";
        return data({ agent: id, session_id: "s", messages: [{ id: "m1", role, content, timestamp: 1 }] });
      },
      changes: () => ({ close() {} }),
    } as unknown as Source;
    const view = glasses(source);
    view.lens.start();
    return { ...view, asked };
  }

  test("draws that agent's history when lina_agent is the second, and the first agent's when it is unset", async () => {
    const second = open({ lina_agent: "ag-2" });
    await settle();
    expect(second.drawn.at(-1)).toBe("둘째 기록");
    expect(second.asked).toEqual(["ag-2"]);

    const first = open({});
    await settle();
    expect(first.drawn.at(-1)).toBe("첫째 기록");
    expect(first.asked).toEqual(["ag-1"]);
  });

  test.each(["before", "after"])("a connection that failed for one agent %s another is shown is not told over that one's words", async (when) => {
    let agent = "ag-1", answered = false, reply: () => void = () => {};
    const streams: ChangeHandlers[] = [];
    const source = {
      read: async (name: string, id?: string) => {
        if (name === "agents") return data(agents);
        if (name === "settings") return data({ lina_agent: agent });
        return data({ items: id === undefined && !answered ? [makeTodo({ id: "q1", title: "Connect Notion?", state: "waiting", on_person: true, todo: { options: ["approve", "reject"] } })] : [] });
      },
      agentTalkHistory: async (id: string) => data({
        agent: id, session_id: "s",
        messages: [{ id: "m1", role: "assistant", content: `Words of ${id}.`, timestamp: 1 }, ...(id === "ag-1" ? [{ id: "card-q1", role: "assistant", content: "", timestamp: 1, ref: { kind: "item", id: "q1" } }] : [])],
      }),
      answer: () => ((answered = true), new Promise((resolve) => (reply = () => resolve({ ok: false, status: 409, code: "connection_not_saved", detail: "The connection could not be saved." })))),
      changes: (_since: string | null, handlers: ChangeHandlers) => (streams.push(handlers), { close() {} }),
    } as unknown as Source;
    const { lens, drawn, touch } = glasses(source);
    lens.start();
    await settle();
    touch({ listEvent: { currentSelectItemIndex: 0 } });
    await settle();
    if (when === "before") {
      reply();
      await settle();
      expect(drawn.at(-1)).toBe("The connection could not be saved.\n\nWords of ag-1.");
    }
    agent = "ag-2";
    streams[0].message(batch("c1"));
    await settle();
    if (when === "after") {
      reply();
      await settle();
    }
    expect(drawn.at(-1)).toBe("Words of ag-2.");
  });

  test("a user's line is prefixed with the person's name, or 나 when the settings read has none", async () => {
    const named = open({ person_name: "도윤" }, "user");
    await settle();
    expect(named.drawn.at(-1)).toBe("도윤: 안녕");

    const plain = open({}, "user");
    await settle();
    expect(plain.drawn.at(-1)).toBe("나: 안녕");
  });
});

describe("a goal's to-do the core raised (lina-app#396)", () => {
  /** What the core sends for these to-dos: its title is the goal's state, its options are codes. */
  const SENT = [
    { state: "stopped", options: ["continue", "stop"] },
    { state: "stuck", options: ["change", "stop"] },
  ] as const;
  const codes = new Set<string>(SENT.flatMap((sent) => [sent.state, ...sent.options]));
  const goal = { id: "g1", kind: "goal", title: "가계부 정리", state: "waiting", on_person: false, goal_id: null, line: "" };
  const todo = (sent: (typeof SENT)[number], line: string) => ({ id: "t1", kind: "todo", title: sent.state, state: "waiting", on_person: true, goal_id: "g1", line, todo: { accepts: { options: [...sent.options], reason: null }, options: [...sent.options] } });

  async function drawnFor(sent: (typeof SENT)[number], line: string) {
    const sentAnswers: string[] = [];
    const source = {
      read: async (name: string) => {
        if (name === "settings") return { kind: "unchanged", at: 0 };
        return data(name === "agents" ? AGENTS : { items: [goal, todo(sent, line)] });
      },
      agentTalkHistory: async () => data({ ...HISTORY, messages: [{ id: "card-t1", role: "assistant", content: "", timestamp: 1, ref: { kind: "item", id: "t1" } }] }),
      answer: async (_id: string, body: { option: string }) => (sentAnswers.push(body.option), { ok: true }),
      changes: () => ({ close() {} }),
    } as unknown as Source;
    let touch: (event: unknown) => void = () => {};
    const pages: { text: string; options: readonly string[] }[] = [];
    const bridge: LensBridge = {
      createStartUpPageContainer: async (page) => (pages.push({ text: page.textObject?.[0]?.content ?? "", options: page.listObject?.[0]?.itemContainer?.itemName ?? [] }), 0),
      rebuildPageContainer: async (page) => (pages.push({ text: page.textObject?.[0]?.content ?? "", options: page.listObject?.[0]?.itemContainer?.itemName ?? [] }), true),
      onEvenHubEvent: (callback) => ((touch = callback as typeof touch), () => {}),
    };
    new Lens(bridge, source, { setTimeout: (handler) => handler(), random: () => 0 }).start();
    await settle();
    const page = pages.at(-1)!;
    touch({ listEvent: { containerID: 2, containerName: "options", currentSelectItemIndex: 0 } });
    await settle();
    return { page, sentAnswers };
  }

  test("draws the goal's title and the state's word, each choice by its label, and a tap sends the code", async () => {
    for (const sent of SENT) {
      const { page, sentAnswers } = await drawnFor(sent, "");
      expect(page.text).toContain("가계부 정리");
      expect(page.options).toHaveLength(sent.options.length);
      for (const shown of [page.text, ...page.options]) for (const code of codes) expect(shown).not.toContain(code);
      expect(sentAnswers).toEqual([sent.options[0]]);
    }
  });

  test("draws the agent's sentence when it wrote one", async () => {
    const { page } = await drawnFor(SENT[1], "같은 오류가 세 번 났어요. 방향을 바꿀까요?");
    expect(page.text).toBe("같은 오류가 세 번 났어요. 방향을 바꿀까요?");
  });
});
