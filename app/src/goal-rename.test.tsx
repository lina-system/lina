import { fireEvent, render, waitFor, within } from "@testing-library/preact";
import { expect, test } from "vitest";
import { App } from "./app";
import { HttpSource } from "./data/http-source";
import { Store } from "./data/store";
import { SyntheticSource } from "./data/synthetic-source";
import { W } from "./words";

// lina-app#412: a goal's title is changed in place in its detail, through the core's rename call (lina#1656).

async function editing() {
  window.history.replaceState(null, "", "/app/#/goals/G1");
  const source = new SyntheticSource();
  const goal = source.scene.rows.find((row) => row.id === "G1")!;
  const old = goal.title;
  const view = render(<App store={new Store(source)} />);
  const screen = await waitFor(() => view.getByTestId("screen-goal"));
  const heading = () => within(screen).getByRole("heading", { level: 1 });
  fireEvent.click(within(screen).getByRole("button", { name: W.renameGoal(old) }));
  const field = await waitFor(() => within(screen).getByRole("textbox", { name: W.goalTitle }) as HTMLInputElement);
  expect(field.value).toBe(old);
  expect(document.activeElement).toBe(field);
  const enter = (title: string) => {
    fireEvent.input(field, { target: { value: title } });
    fireEvent.keyDown(field, { key: "Enter" });
  };
  return { source, goal: () => source.scene.rows.find((row) => row.id === "G1")!, old, screen, heading, field, enter };
}

test("a goal's title typed over in its head and sent with Enter is the head's new title", async () => {
  const { screen, heading, enter } = await editing();
  enter("배포 안내문 정리");
  await waitFor(() => expect(heading().textContent).toBe("배포 안내문 정리"));
  expect(within(screen).queryByRole("textbox")).toBeNull();
  expect(within(screen).queryByRole("alert")).toBeNull();
});

test("a rename posts the title to the goal's title route", async () => {
  const calls: unknown[] = [];
  const fetchImpl = (async (url: string, init?: RequestInit) => {
    calls.push([init?.method, url, JSON.parse(String(init?.body))]);
    return new Response("{}", { status: 200 });
  }) as typeof fetch;
  await new HttpSource({ fetch: fetchImpl, token: () => "token-a" }).rename("G 1", { title: "배포 안내문 정리" });
  expect(calls).toEqual([["POST", "/api/lina/work/items/G%201/title", { title: "배포 안내문 정리" }]]);
});

test("an empty title sends nothing and the field stays open", async () => {
  const { source, old, screen, field, enter } = await editing();
  const sent: string[] = [];
  const rename = source.rename.bind(source);
  source.rename = (id, body) => (sent.push(body.title), rename(id, body));
  enter("  ");
  expect(sent).toEqual([]);
  expect(within(screen).getByRole("textbox", { name: W.goalTitle })).toBe(field);
  expect(within(screen).queryByRole("alert")).toBeNull();
  fireEvent.keyDown(field, { key: "Escape" });
  await waitFor(() => expect(within(screen).getByRole("heading", { level: 1 }).textContent).toBe(old));
});

test.each([
  ["empty_title", W.renameRefused.empty_title],
  ["unknown_item", W.renameRefused.unknown_item],
  ["title_locked", W.renameFailed],
])("a rename the core refuses with %s shows the app's line, never the core's message", async (code, line) => {
  const { source, goal, old, screen, field, enter } = await editing();
  source.rename = async () => ({ ok: false, status: 400, detail: "core message text", code });
  enter("배포 안내문 정리");
  await waitFor(() => expect(within(screen).getByRole("alert").textContent).toBe(line));
  expect(screen.textContent).not.toContain("core message text");
  expect(field.value).toBe("배포 안내문 정리");
  expect(goal().title).toBe(old);
});

test("a rename this device may not make says so and offers no 다시 시도 (lina-app#509)", async () => {
  const { source, screen, enter } = await editing();
  source.rename = async () => ({ ok: false, status: 403, detail: "core message text", code: "not_owner_device" });
  enter("배포 안내문 정리");
  await waitFor(() => expect(within(screen).getByRole("alert").textContent).toBe("이 기기에서는 바꿀 수 없음"));
  expect(screen.textContent).not.toContain(W.retry);
});

test("a refusal's code is read off the core's error body", async () => {
  const fetchImpl = (async () => new Response(JSON.stringify({ error: { code: "empty_title", message: "the title is empty" } }), { status: 400 })) as unknown as typeof fetch;
  const result = await new HttpSource({ fetch: fetchImpl, token: () => "token-a" }).rename("G1", { title: "" });
  expect(result).toEqual({ ok: false, status: 400, detail: "the title is empty", code: "empty_title" });
});
