import { act, cleanup, fireEvent, screen, waitFor, within } from "@testing-library/preact";
import { afterEach, describe, expect, test, vi } from "vitest";
import { SyntheticSource } from "./data/synthetic-source";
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
    send(talk, "깨지는 변경은 맨 위에 올려 주세요");
    await waitFor(() => expect(item).toHaveBeenCalledTimes(1));
    expect([item.mock.calls[0][0], item.mock.calls[0][1].parts]).toEqual(["G1", [{ type: "text", text: "깨지는 변경은 맨 위에 올려 주세요" }]]);
    expect(agent).not.toHaveBeenCalled();
    await waitFor(() => expect(talk.queryByTestId("talk-target")).toBeNull());
    send(talk, "오늘 점심은 뭐예요?");
    await waitFor(() => expect(agent).toHaveBeenCalledTimes(1));
    expect(item).toHaveBeenCalledTimes(1);
  });

  test("the goal stays the target while the line above the field shows another goal", async () => {
    const source = new SyntheticSource();
    source.scene.rows.find((row) => row.id === "G4")!.state = "running";
    const item = vi.spyOn(source, "talk");
    const { talk, side } = await chatWithGoal(source, "G4");
    fireEvent.click(side.getByRole("button", { name: toGoal }));
    await waitFor(() => expect(talk.getByTestId("talk-target").textContent).toContain("온보딩 문서 갱신"));
    expect(talk.getByTestId("doing-line").textContent).toContain("릴리스 노트 정리");
    send(talk, "새 가이드에 설치 화면도 넣어 주세요");
    await waitFor(() => expect(item).toHaveBeenCalledTimes(1));
    expect(item.mock.calls[0][0]).toBe("G4");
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
  });

  test("an approval or a question is never a target: only a goal offers it", async () => {
    const { side } = await chatWithGoal(new SyntheticSource(), "G1");
    expect(side.getByRole("button", { name: toGoal })).toBeTruthy();
    const { side: todoSide } = await chatWithGoal(new SyntheticSource(), "T2");
    expect(todoSide.queryByRole("button", { name: toGoal })).toBeNull();
  });
});
