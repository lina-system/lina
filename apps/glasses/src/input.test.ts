import { waitForEvenAppBridge } from "@evenrealities/even_hub_sdk";
import { expect, test } from "vitest";
import { InputCheck, type InputBridge } from "./input";

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

async function check(accepts: () => boolean = () => true) {
  const host = await waitForEvenAppBridge();
  const lens: string[] = [], captures: string[] = [];
  let clock = 0;
  const bridge: InputBridge = {
    createStartUpPageContainer: async (page) => (lens.push(page.textObject?.[0]?.content ?? ""), 0),
    rebuildPageContainer: async (page) => {
      lens.push(page.textObject?.[0]?.content ?? "");
      captures.push([...(page.textObject ?? []), ...(page.listObject ?? [])].filter((container) => container.isEventCapture === 1).map((container) => container.containerName).join());
      return accepts();
    },
    textContainerUpgrade: async (change) => (lens.push(change.content ?? ""), true),
    onEvenHubEvent: (callback) => host.onEvenHubEvent(callback),
  };
  const root = document.createElement("div");
  new InputCheck(bridge, root, () => (clock += 100)).start();
  await settle();
  const choose = async (step: string) => {
    [...root.querySelectorAll("button")].find((button) => button.textContent === step)!.click();
    await settle();
  };
  /** An event pushed as the phone app pushes it, through the maker's SDK. */
  const send = async (type: string, jsonData: Record<string, unknown>) => {
    window._listenEvenAppMessage({ type: "listen_even_app_data", method: "evenHubEvent", data: { type, jsonData } });
    await settle();
  };
  return { lens, captures, choose, send, report: () => root.querySelector("textarea")!.value, note: () => root.querySelector("[role=status]")!.textContent };
}

const row = (report: string, step: string) => report.split("\n").filter((line) => line.startsWith(`| ${step} |`));

test("an event is recorded as the glasses sent it, under the step chosen on the phone", async () => {
  const { lens, choose, send, report } = await check();
  await choose("text | swipe up");
  await send("textEvent", { Container_ID: 1, Container_Name: "talk", Event_Type: 1 });
  // The SDK drops a type it does not know and the client would read the rest as a press.
  await send("sysEvent", { eventType: 42, eventSource: 2 });
  await choose("list | press");
  await send("listEvent", { containerID: 2, containerName: "options", currentSelectItemIndex: 1 });
  expect(row(report(), "text | swipe up")).toEqual([
    '| text | swipe up | 1 | 100 | textEvent | talk | 1 | - | `{"type":"textEvent","jsonData":{"Container_ID":1,"Container_Name":"talk","Event_Type":1}}` |',
    '| text | swipe up | 2 | 200 | sysEvent | - | 42 | - | `{"type":"sysEvent","jsonData":{"eventType":42,"eventSource":2}}` |',
  ]);
  expect(row(report(), "list | press")).toEqual(['| list | press | 3 | 300 | listEvent | options | - | 1 | `{"type":"listEvent","jsonData":{"containerID":2,"containerName":"options","currentSelectItemIndex":1}}` |']);
  expect(lens.at(-1)).toContain("#3");
});

test("an event of a kind the SDK does not know keeps the name the glasses gave it", async () => {
  const { lens, choose, send, report } = await check();
  await choose("text | press");
  await send("gestureEvent", { eventType: 1 });
  expect(row(report(), "text | press")).toEqual(['| text | press | 1 | 100 | gestureEvent | - | 1 | - | `{"type":"gestureEvent","jsonData":{"eventType":1}}` |']);
  expect(lens.at(-1)).toContain("gestureEvent");
});

test("a gesture that was tried and reported nothing reads differently from one not tried", async () => {
  const { choose, report } = await check();
  await choose("text | swipe down");
  expect(row(report(), "text | swipe down")).toEqual(["| text | swipe down | no event | | | | | | |"]);
  expect(row(report(), "list | swipe down")).toEqual(["| list | swipe down | not run | | | | | | |"]);
});

test("each step captures input on its own container, and events do not redraw the list under the finger", async () => {
  const { captures, choose, send } = await check();
  await choose("text | press");
  await choose("list | press");
  await choose("list | swipe down");
  await send("listEvent", { containerID: 2, eventType: 2 });
  expect(captures).toEqual(["options"]);
  await choose("text | swipe down");
  expect(captures).toEqual(["options", "talk"]);
});

test("a page the glasses refuse is said on the phone, so its silence is not read as a missing gesture", async () => {
  let accepts = false;
  const { choose, send, note } = await check(() => accepts);
  expect(note()).toBe("");
  await choose("list | press");
  expect(note()).toContain("refused");
  // The text of the page that stayed can still change, which says nothing about the refused one.
  await send("sysEvent", {});
  expect(note()).toContain("refused");
  accepts = true;
  await choose("text | press");
  expect(note()).toBe("");
});
