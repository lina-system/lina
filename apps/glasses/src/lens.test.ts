import { describe, expect, test } from "vitest";
import type { AgentTalkHistory, ChangeMessage, Items } from "../../client/src/api/client";
import type { ChangeHandlers, ReadResult, Source } from "../../client/src/data/source";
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
    read: async (name: string) => {
      if (name === "agents") return data(AGENTS);
      if (name === "settings") return { kind: "unchanged", at: 0 };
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
  const bridge: LensBridge = {
    createStartUpPageContainer: async (page) => (drawn.push(page.textObject?.[0]?.content ?? ""), 0),
    rebuildPageContainer: async (page) => (drawn.push(page.textObject?.[0]?.content ?? ""), true),
    onEvenHubEvent: () => () => {},
  };
  const lens = new Lens(bridge, source, { setTimeout: (handler) => handler(), random: () => 0 });
  return { lens, drawn };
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
  const question = (id: string, title: string) => ({ id, kind: "todo", title, state: "waiting", on_person: true, todo: { options: ["화요일", "목요일"] } });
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

  test("a late refusal of a question no longer open draws nothing over the next one", async () => {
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
    answers[0].settle({ ok: false, status: 409, detail: "not_open" });
    await settle();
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
});

describe("an answer whose acknowledgement is lost (lina#1683)", () => {
  type Core = { answer: string | null; reachable: boolean; refuse?: { status: number; detail: string } };

  /** A core that holds one question, whose replies the test can lose before or after the answer is recorded. */
  function lossy(write: (core: Core, option: string) => unknown) {
    const core: Core = { answer: null, reachable: true }, sent: string[] = [];
    const item = () => ({ id: "q1", kind: "todo", title: "언제가 좋아요?", line: "", goal_id: null, state: core.answer === null ? "waiting" : "done", on_person: core.answer === null, todo: { options: ["화요일", "목요일"], answer: core.answer } });
    const source = {
      read: async (name: string) => {
        if (name === "settings") return { kind: "unchanged", at: 0 };
        if (name === "agents") return data(AGENTS);
        return core.reachable ? data({ items: [item()] }) : failed;
      },
      agentTalkHistory: async () => data({ ...HISTORY, messages: [{ id: "card-q1", role: "assistant", content: "", timestamp: 1, ref: { kind: "item", id: "q1" } }] }),
      answer: async (_id: string, body: { option: string }) => (sent.push(body.option), write(core, body.option)),
      changes: () => ({ close() {} }),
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
    return { core, sent, drawn, press };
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

  test("while the core cannot be read, a press reads before it writes, and an answer from the phone stands", async () => {
    const { core, sent, drawn, press } = lossy((held) => ((held.reachable = false), LOST));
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
});

describe("moving through the lens (lina#82)", () => {
  const PRESS = { sysEvent: {} }, DOUBLE = { sysEvent: { eventType: 3 } };
  const swipe = (eventType: 1 | 2) => ({ textEvent: { containerID: 1, containerName: "talk", eventType } });
  const said = ["하나", "둘", "셋"].map((content, at) => ({ id: `m${at}`, role: "assistant" as const, content, timestamp: at }));
  const upTo = (count: number) => said.slice(0, count).map((message) => message.content).join("\n\n");

  async function open(options: string[] = []) {
    const sent: string[] = [];
    const question = { id: "q1", kind: "todo", title: "언제가 좋아요?", line: "", goal_id: null, state: "waiting", on_person: true, todo: { options } };
    const card = { id: "card-q1", role: "assistant", content: "", timestamp: 3, ref: { kind: "item", id: "q1" } };
    const source = {
      read: async (name: string) => (name === "settings" ? { kind: "unchanged", at: 0 } : data(name === "agents" ? AGENTS : { items: options.length ? [question] : [] })),
      agentTalkHistory: async () => data({ ...HISTORY, messages: options.length ? [...said, card] : said }),
      answer: async (_id: string, body: { option: string }) => (sent.push(body.option), { ok: true }),
      changes: () => ({ close() {} }),
    } as unknown as Source;
    let touch: (event: unknown) => void = () => {};
    const pages: { text: string; options: readonly string[] }[] = [];
    const keep: LensBridge["rebuildPageContainer"] = async (page) => (pages.push({ text: page.textObject?.[0]?.content ?? "", options: page.listObject?.[0]?.itemContainer?.itemName ?? [] }), true);
    const bridge: LensBridge = {
      createStartUpPageContainer: async (page) => (await keep(page), 0),
      rebuildPageContainer: keep,
      onEvenHubEvent: (callback) => ((touch = callback as typeof touch), () => {}),
    };
    new Lens(bridge, source, { setTimeout: (handler) => handler(), random: () => 0 }).start();
    await settle();
    const after = async (event: unknown) => {
      touch(event);
      await settle();
      return pages.at(-1)!;
    };
    return { sent, after };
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

  test("while a question waits, a double press goes back through the messages and a press returns to the options", async () => {
    const { after } = await open(["화요일", "목요일"]);
    expect((await after(DOUBLE)).text).toBe(`${upTo(3)}\n\n언제가 좋아요?`);
    expect((await after(DOUBLE)).text).toBe(upTo(3));
    expect((await after(PRESS)).options).toHaveLength(2);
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
  test("a tap on an option goes out as the glasses client", async () => {
    const answers: { path: string; client: string | null; body: unknown }[] = [];
    const reply = (json: unknown, status = 200) => new Response(JSON.stringify(json), { status, headers: { "Content-Type": "application/json" } });
    const card = { id: "card-q1", role: "assistant", content: "", timestamp: 1, ref: { kind: "item", id: "q1" } };
    const question = { id: "q1", kind: "todo", title: "언제가 좋아요?", state: "waiting", on_person: true, todo: { options: ["화요일", "목요일"] } };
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
    touch({ listEvent: { containerID: 2, containerName: "options", currentSelectItemIndex: 1 } });
    await settle();
    expect(answers).toEqual([{ path: "/api/lina/goals/items/q1/answer", client: "glasses", body: { option: "목요일" } }]);
  });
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
  const todo = (sent: (typeof SENT)[number], line: string) => ({ id: "t1", kind: "todo", title: sent.state, state: "waiting", on_person: true, goal_id: "g1", line, todo: { options: [...sent.options] } });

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
