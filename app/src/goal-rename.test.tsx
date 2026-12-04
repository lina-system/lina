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

test("an empty title is refused in the core's words and the goal keeps its title", async () => {
  const { goal, old, screen, heading, field, enter } = await editing();
  enter("");
  await waitFor(() => expect(within(screen).getByRole("alert").textContent).toBe("the title is empty"));
  expect(field.value).toBe("");
  expect(goal().title).toBe(old);
  await waitFor(() => expect(field.disabled).toBe(false));
  fireEvent.keyDown(field, { key: "Escape" });
  await waitFor(() => expect(heading().textContent).toBe(old));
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
