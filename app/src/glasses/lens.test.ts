import { describe, expect, test } from "vitest";
import type { AgentTalkHistory, ChangeMessage, Items } from "../api/client";
import type { ChangeHandlers, ReadResult, Source } from "../data/source";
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
    const streams: ChangeHandlers[] = [];
    let open = "q1";
    const source = {
      read: async (name: string) => {
        if (name === "settings") return { kind: "unchanged", at: 0 };
        return data(name === "agents" ? AGENTS : { items: [question(open, open === "q1" ? "첫 질문" : "다음 질문")] });
      },
      agentTalkHistory: async () => data(asking(open)),
      answer: (id: string) => new Promise((settle) => answers.push({ id, settle })),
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
    return { lens, drawn, answers, streams, press, next: () => (open = "q2") };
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
