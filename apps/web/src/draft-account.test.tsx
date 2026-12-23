import { act, cleanup, fireEvent, screen, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test } from "vitest";
import { TOKEN_KEY } from "../../client/src/data/token";
import { W } from "../../client/src/words";
import { SyntheticSource } from "./data/synthetic-source";
import { navigate } from "./router";
import { openApp, settle, signedIn, typeText } from "./test/helpers";

afterEach(async () => {
  await act(async () => cleanup());
  localStorage.clear();
  sessionStorage.clear();
});

const chat = () => within(screen.getByTestId("agent-talk"));
const field = () => chat().getByRole("textbox") as HTMLTextAreaElement;
const send = () => fireEvent.click(chat().getByRole("button", { name: W.send }));
const enter = async (token: string) => {
  fireEvent.input(await screen.findByLabelText(W.appToken), { target: { value: token } });
  fireEvent.click(screen.getByRole("button", { name: W.enter }));
  await screen.findByTestId("agent-talk");
};
async function open() {
  const posted: { token: string | null; body: string }[] = [];
  await openApp("#/talk/ag-1", { source: signedIn(new SyntheticSource(), ["agentTalk"], async (_, init) => {
    posted.push({ token: new Headers(init?.headers).get("X-Lina-Token"), body: String(init?.body) });
    return new Response(null, { status: 429 });
  }) });
  typeText(field(), "draft of the first account");
  return posted;
}

test("a draft is not sent with the token another window stored", async () => {
  const posted = await open();
  localStorage.setItem(TOKEN_KEY, "token-b");
  send();
  await act(settle);
  expect(posted).toEqual([]);
});

test("a draft is gone once another window signed in with a different token", async () => {
  await open();
  localStorage.setItem(TOKEN_KEY, "token-b");
  await act(async () => { window.dispatchEvent(new StorageEvent("storage", { key: TOKEN_KEY, oldValue: "token-a", newValue: "token-b" })); });
  await enter("token-b");
  expect(field().value).toBe("");
});

test("a draft stays while the same token is stored again", async () => {
  await open();
  await act(async () => { window.dispatchEvent(new StorageEvent("storage", { key: TOKEN_KEY, oldValue: null, newValue: "token-a" })); });
  expect(field().value).toBe("draft of the first account");
});

test("a draft is gone after signing out and in with a different token in the same window", async () => {
  await open();
  await act(async () => navigate({ name: "setting", page: "devices" }));
  fireEvent.click(await screen.findByTestId("forget-device"));
  await act(async () => navigate({ name: "talk", id: "ag-1" }));
  await enter("token-b");
  await waitFor(() => expect(field().value).toBe(""));
});
