import { act, cleanup, fireEvent, screen, waitFor, within } from "@testing-library/preact";
import { afterEach, describe, expect, test, vi } from "vitest";
import { SyntheticSource } from "./data/synthetic-source";
import { navigate } from "./router";
import { openApp, typeText } from "./test/helpers";

afterEach(async () => {
  await act(async () => cleanup());
  vi.restoreAllMocks();
  document.body.innerHTML = "";
  localStorage.clear();
});

// A goal opened beside the chat can take the next message from the chat's one write field, once (lina#793). Nothing
// reads the goal shown or the newest question as the target: only the person's press does.
const toGoal = "이 목표에 말하기", clearTarget = "목표 지정 해제";

async function chatWithGoal(source: SyntheticSource, goal: string) {
  const view = await openApp(`#/talk/ag-1/items/${goal}`, { source });
  const talk = within(view.getByTestId("agent-talk"));
  const side = within(await waitFor(() => screen.getByTestId("side-panel")));
  return { view, talk, side };
}

const form = (talk: ReturnType<typeof within>) => (talk.getByRole("textbox", { name: "메시지" }) as HTMLElement).closest(".talk-form") as HTMLElement;

function send(talk: ReturnType<typeof within>, text: string) {
  typeText(talk.getByRole("textbox", { name: "메시지" }) as HTMLTextAreaElement, text);
  fireEvent.click(talk.getByRole("button", { name: "보내기" }));
}

describe("a message to one goal from the chat's write field", () => {
  test("pressed on the goal, the next message goes to that goal once, then the field writes to the agent again", async () => {
    const source = new SyntheticSource();
    const item = vi.spyOn(source, "talk"), agent = vi.spyOn(source, "agentTalk");
    const { talk, side } = await chatWithGoal(source, "G1");
    fireEvent.click(side.getByRole("button", { name: toGoal }));
    const target = await waitFor(() => talk.getByTestId("talk-target"));
    expect(target.textContent).toContain("릴리스 노트 정리");
    expect(talk.queryByTestId("doing-line")).toBeNull();
    expect(form(talk).textContent!.split("릴리스 노트 정리").length - 1).toBe(1);
    send(talk, "깨지는 변경은 맨 위에 올려 주세요");
    await waitFor(() => expect(item).toHaveBeenCalledTimes(1));
    expect([item.mock.calls[0][0], item.mock.calls[0][1].parts]).toEqual(["G1", [{ type: "text", text: "깨지는 변경은 맨 위에 올려 주세요" }]]);
    expect(agent).not.toHaveBeenCalled();
    await waitFor(() => expect(talk.queryByTestId("talk-target")).toBeNull());
    expect(talk.getByTestId("doing-line").textContent).toContain("릴리스 노트 정리");
    expect(form(talk).textContent).not.toContain("보낼 곳");
    send(talk, "오늘 점심은 뭐예요?");
    await waitFor(() => expect(agent).toHaveBeenCalledTimes(1));
    expect(item).toHaveBeenCalledTimes(1);
  });

  test("the goal stays the target while another goal is running, and the one row above the field names only the target", async () => {
    const source = new SyntheticSource();
    source.scene.rows.find((row) => row.id === "G4")!.state = "running";
    const item = vi.spyOn(source, "talk");
    const { talk, side } = await chatWithGoal(source, "G4");
    fireEvent.click(side.getByRole("button", { name: toGoal }));
    await waitFor(() => expect(talk.getByTestId("talk-target").textContent).toContain("온보딩 문서 갱신"));
    expect(talk.queryByTestId("doing-line")).toBeNull();
    expect(form(talk).textContent).not.toContain("릴리스 노트 정리");
    send(talk, "새 가이드에 설치 화면도 넣어 주세요");
    await waitFor(() => expect(item).toHaveBeenCalledTimes(1));
    expect(item.mock.calls[0][0]).toBe("G4");
    await waitFor(() => expect(talk.getByTestId("doing-line").textContent).toContain("릴리스 노트 정리"));
    expect(talk.queryByTestId("talk-target")).toBeNull();
  });

  test("cleared, or left for another agent, the target is gone and the draft stays in the field", async () => {
    const source = new SyntheticSource();
    const item = vi.spyOn(source, "talk"), agent = vi.spyOn(source, "agentTalk");
    const { talk, side } = await chatWithGoal(source, "G1");
    fireEvent.click(side.getByRole("button", { name: toGoal }));
    typeText(talk.getByRole("textbox", { name: "메시지" }) as HTMLTextAreaElement, "이건 기본 대화로");
    fireEvent.click(await waitFor(() => talk.getByRole("button", { name: clearTarget })));
    expect(talk.queryByTestId("talk-target")).toBeNull();
    expect((talk.getByRole("textbox", { name: "메시지" }) as HTMLTextAreaElement).value).toBe("이건 기본 대화로");
    fireEvent.click(talk.getByRole("button", { name: "보내기" }));
    await waitFor(() => expect(agent).toHaveBeenCalledTimes(1));
    expect(item).not.toHaveBeenCalled();

    fireEvent.click(side.getByRole("button", { name: toGoal }));
    await waitFor(() => talk.getByTestId("talk-target"));
    await act(async () => navigate({ name: "talk", id: "ag-2" }));
    await act(async () => navigate({ name: "talk", id: "ag-1" }));
    const back = within(await waitFor(() => screen.getByTestId("agent-talk")));
    await waitFor(() => expect(back.getByRole("textbox", { name: "메시지" })).toBeTruthy());
    expect(back.queryByTestId("talk-target")).toBeNull();
  });

  test("the message stays in the chat as the person's line with the goal's name, which opens the goal; the goal's reply stays there", async () => {
    const source = new SyntheticSource();
    const { view, talk, side } = await chatWithGoal(source, "G1");
    fireEvent.click(side.getByRole("button", { name: toGoal }));
    send(talk, "깨지는 변경은 맨 위에 올려 주세요");
    const line = () => talk.getAllByTestId("talk-mine").filter((each) => each.textContent?.includes("깨지는 변경은 맨 위에 올려 주세요"));
    await waitFor(() => expect(line()).toHaveLength(1));
    await waitFor(() => expect(within(line()[0]).getByTestId("talk-to-goal").textContent).toBe("릴리스 노트 정리"));
    view.unmount();

    const again = await openApp("#/talk/ag-1", { source });
    const reread = within(again.getByTestId("agent-talk"));
    await waitFor(() => expect(reread.getAllByTestId("talk-mine").filter((each) => each.textContent?.includes("깨지는 변경은 맨 위에 올려 주세요"))).toHaveLength(1));
    expect(reread.queryAllByTestId("talk-reply").some((each) => each.textContent?.includes("깨지는 변경"))).toBe(false);
    fireEvent.click(reread.getByTestId("talk-to-goal"));
    await waitFor(() => expect(window.location.hash).toBe("#/talk/ag-1/items/G1"));
  });

  test("an approval or a question is never a target: only a goal offers it", async () => {
    const { view, side } = await chatWithGoal(new SyntheticSource(), "G1");
    expect(side.getByRole("button", { name: toGoal })).toBeTruthy();
    view.unmount();
    const { side: todoSide } = await chatWithGoal(new SyntheticSource(), "T2");
    expect(todoSide.queryByRole("button", { name: toGoal })).toBeNull();
  });
});
