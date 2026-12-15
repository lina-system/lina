import { cleanup, fireEvent, render } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { SyntheticSource } from "./data/synthetic-source";
import { OAuthForm } from "./screens/oauth";
import { W } from "./words";

afterEach(cleanup);

test("manual sign-in sends only the query and clears the pasted address", async () => {
  const source = new SyntheticSource();
  const complete = vi.spyOn(source, "completeOAuth");
  const view = render(<OAuthForm source={source} agents={[{ id: "alpha", name: "Alpha" }]} />);
  fireEvent.input(view.getByLabelText(W.mcpRoute), { target: { value: "mail" } });
  fireEvent.click(view.getByText(W.signIn));
  const field = await view.findByLabelText(W.callback);
  const paste = (value: string) => {
    fireEvent.input(field, { target: { value } });
    fireEvent.click(view.getByText(W.finishLogin));
  };
  paste("http://localhost:43123/callback?state=demo&code=sample");
  expect((await view.findByRole("alert")).textContent).toBe(W.badCallback);
  expect(complete).not.toHaveBeenCalled();
  expect((field as HTMLInputElement).value).toBe("");
  paste("http://127.0.0.1:43123/callback?state=demo&code=sample%2Bvalue");
  await view.findByText(W.loggedIn);
  expect(complete).toHaveBeenCalledWith("demo", "state=demo&code=sample%2Bvalue");
  fireEvent.click(view.getByText(W.signOutMcp));
  await view.findByText(W.signIn);
});

test("switching callbacks cancels the previous flow", async () => {
  const source = new SyntheticSource();
  const cancel = vi.spyOn(source, "cancelOAuth");
  const view = render(<OAuthForm source={source} agents={[{ id: "alpha", name: "Alpha" }]} />);
  fireEvent.input(view.getByLabelText(W.mcpRoute), { target: { value: "mail" } });
  fireEvent.click(view.getByText(W.signIn));
  for (const callback of ["http://localhost:43123/callback", "lina://oauth/callback"]) {
    fireEvent.click(await view.findByText(W.nextLogin));
    await view.findByPlaceholderText(callback);
  }
  fireEvent.click(view.getByText(W.cancel));
  await view.findByText(W.signIn);
  expect(cancel).toHaveBeenCalledTimes(3);
});

test.each(["completed", "cancelled"] as const)("on browser return the owner sees %s from the active flow", async status => {
  const source = new SyntheticSource();
  const view = render(<OAuthForm source={source} agents={[{ id: "alpha", name: "Alpha" }]} />);
  fireEvent.input(view.getByLabelText(W.mcpRoute), { target: { value: "mail" } });
  fireEvent.click(view.getByText(W.signIn));
  await view.findByLabelText(W.callback);
  if (status === "completed") await source.completeOAuth("demo", "state=demo&code=example");
  else await source.cancelOAuth("demo");
  window.dispatchEvent(new Event("focus"));
  await view.findByText(status === "completed" ? W.loggedIn : W.loginCancelled);
  expect(view.queryByLabelText(W.callback)).toBeNull();
  expect(view.getByText(status === "completed" ? W.signOutMcp : W.signIn)).toBeTruthy();
});

test("a provider denial cancels the flow without sending the pasted address", async () => {
  const source = new SyntheticSource();
  const cancel = vi.spyOn(source, "cancelOAuth"), complete = vi.spyOn(source, "completeOAuth");
  const view = render(<OAuthForm source={source} agents={[{ id: "alpha", name: "Alpha" }]} />);
  fireEvent.input(view.getByLabelText(W.mcpRoute), { target: { value: "mail" } });
  fireEvent.click(view.getByText(W.signIn));
  fireEvent.input(await view.findByLabelText(W.callback), { target: { value: "http://127.0.0.1:43123/callback?state=demo&error=access_denied" } });
  fireEvent.click(view.getByText(W.finishLogin));
  await view.findByText(W.loginCancelled);
  expect(cancel).toHaveBeenCalledWith("demo");
  expect(complete).not.toHaveBeenCalled();
});
