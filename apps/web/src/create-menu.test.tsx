import { cleanup, fireEvent, waitFor } from "@testing-library/preact";
import { afterEach, expect, test } from "vitest";
import { openApp } from "./test/helpers";
import { W } from "../../client/src/words";

afterEach(() => { cleanup(); localStorage.clear(); sessionStorage.clear(); });

const start = async (hash: string) => {
  const view = await openApp(hash, { wide: true });
  fireEvent.click(view.getByTestId("create"));
  return view;
};

test("the + menu takes the keyboard, wraps with the arrows and gives it back on Escape", async () => {
  const view = await start("#/feed"), menu = view.getByRole("menu", { name: W.create });
  const [message, todo] = view.getAllByRole("menuitem");
  expect([message.textContent, todo.textContent]).toEqual([W.newMessage, W.newTodo]);
  expect(document.activeElement).toBe(message);
  fireEvent.keyDown(menu, { key: "ArrowUp" });
  expect(document.activeElement).toBe(todo);
  fireEvent.keyDown(menu, { key: "ArrowDown" });
  expect(document.activeElement).toBe(message);
  fireEvent.keyDown(menu, { key: "End" });
  expect(document.activeElement).toBe(todo);
  fireEvent.keyDown(menu, { key: "Escape" });
  expect(view.queryByRole("menu")).toBeNull();
  expect(document.activeElement).toBe(view.getByTestId("create"));
  expect(location.hash).toBe("#/feed");
});

test("New message opens a conversation with the cursor in its field, from another screen and from the conversation itself", async () => {
  const view = await start("#/feed");
  fireEvent.click(view.getByTestId("create-message"));
  await waitFor(() => expect(document.activeElement?.closest(".agent-talk-form")).toBeTruthy());
  expect(location.hash).toMatch(/^#\/talk\//);
  const at = location.hash;
  fireEvent.click(view.getByTestId("create"));
  fireEvent.click(view.getByTestId("create-message"));
  expect(document.activeElement?.closest(".agent-talk-form")).toBeTruthy();
  expect(location.hash).toBe(at);
});

test("New to-do opens the list with the cursor in the quick add field, also when the list is already open", async () => {
  const view = await start("#/desk"), inForm = () => document.activeElement?.closest(".quick-add-form");
  fireEvent.click(view.getByTestId("create-todo"));
  await waitFor(() => expect(inForm()).toBeTruthy());
  expect(location.hash).toBe("#/todos");
  fireEvent.click(view.getByTestId("create"));
  fireEvent.click(view.getByTestId("create-todo"));
  expect(inForm()).toBeTruthy();
});
