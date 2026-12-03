import { fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import type { AgentTalkHistory, TalkRequest } from "./api/client";
import { App } from "./app";
import type { ReadResult } from "./data/source";
import { Store } from "./data/store";
import { APP_FIRST_LINE, SyntheticSource, TALK_FRAME_MS, TALK_REPLY_DELTAS } from "./data/synthetic-source";
import { W } from "./words";

afterEach(() => {
  vi.unstubAllGlobals();
});

/** The history read lands only when the test lets it, and by then holds the message sent from the page, as the core's would. */
class LateHistory extends SyntheticSource {
  sentId: string | undefined;
  land: () => Promise<void> = async () => {};

  override async talk(id: string, body: TalkRequest, signal?: AbortSignal) {
    const result = await super.talk(id, body, signal);
    if (!result.ok) return result;
    const events = result.events;
    const keep = (sentId: string | undefined) => (this.sentId = sentId);
    return {
      ok: true as const,
      events: (async function* () {
        for await (const event of events) {
          if (event.event === "talk.started") keep(event.data.message_id);
          yield event;
        }
      })(),
    };
  }

  override itemTalkHistory(id: string): Promise<ReadResult<AgentTalkHistory>> {
    return new Promise((resolve) => {
      this.land = async () => {
        const read = await super.itemTalkHistory(id);
        // The core points the owner's words on an item at that item; they stay words.
        if (read.kind === "data") read.data.messages.push({ id: this.sentId!, role: "user", content: `${APP_FIRST_LINE}\n지금 보낸 말`, timestamp: read.at, ref: { kind: "item", id } });
        resolve(read);
      };
    });
  }
}

// lina-app#337
test("a goal shows its own line and its conversation, and a turn sent in the page stays after a later history read", async () => {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: true, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", "/app/#/goals/G1");
  const source = new LateHistory();
  const goal = source.scene.rows.find((row) => row.id === "G1")!;
  const view = render(<App store={new Store(source)} />);
  const screen = await waitFor(() => view.getByTestId("screen-goal"));
  expect(within(screen).getByTestId("goal-line").textContent).toBe(goal.line);
  expect(within(screen).queryByText(W.ownerWords)).toBeNull();

  const box = within(screen).getByTestId("talk");
  const mine = () => within(box).queryAllByTestId("talk-mine").map((each) => each.textContent);
  fireEvent.input(within(box).getByRole("textbox"), { target: { value: "지금 보낸 말" } });
  fireEvent.click(within(box).getByRole("button", { name: W.send }));
  await waitFor(() => expect(mine()).toEqual(["지금 보낸 말"]));
  await waitFor(() => expect(source.sentId).toBeDefined(), { timeout: TALK_FRAME_MS * 4 });
  await source.land();
  await waitFor(() => expect(mine()).toEqual(["이번 릴리스 노트는 어디까지 정리됐어요?", "깨지는 변경은 맨 위에 올려 주세요.", "지금 보낸 말"]));
  await waitFor(() => expect(within(box).getAllByTestId("talk-reply").at(-1)!.textContent).toBe(TALK_REPLY_DELTAS.join("")), { timeout: TALK_FRAME_MS * 12 });
  expect(within(box).queryByTestId("item-card")).toBeNull();
}, 15_000);
