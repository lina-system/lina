import { act, cleanup, fireEvent, render } from "@testing-library/preact";
import type { Source } from "../../client/src/data/source";
import { openGate } from "./test/helpers";
import { afterEach, expect, test, vi } from "vitest";
import { SyntheticSource } from "./data/synthetic-source";
import { OAuthForm } from "./screens/oauth";
import { W } from "../../client/src/words";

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

test("a failed cancellation stops status reads and ignores a late completion until an explicit retry", async () => {
  const source: Source = new SyntheticSource(), gate = openGate();
  const start = vi.spyOn(source, "startOAuth"), read = source.oauthStatus.bind(source);
  const cancel = vi.spyOn(source, "cancelOAuth").mockResolvedValueOnce({ ok: false, status: 500, detail: null });
  const status = vi.spyOn(source, "oauthStatus").mockImplementation(async (id, signal) => { await gate.promise; return read(id, signal); });
  const view = render(<OAuthForm source={source} agents={[{ id: "alpha", name: "Alpha" }]} />);
  fireEvent.input(view.getByLabelText(W.mcpRoute), { target: { value: "mail" } });
  fireEvent.click(view.getByText(W.signIn));
  await view.findByLabelText(W.callback);
  window.dispatchEvent(new Event("focus"));
  expect(status).toHaveBeenCalledTimes(1);
  fireEvent.click(view.getByText(W.cancel));
  await view.findByRole("alert");
  await act(async () => {
    await source.completeOAuth("demo", "state=demo&code=example");
    gate.open();
    window.dispatchEvent(new Event("focus"));
  });
  expect(status).toHaveBeenCalledTimes(1);
  expect(view.queryByText(W.loggedIn)).toBeNull();
  expect(view.queryByText(W.loginCancelled)).toBeNull();
  fireEvent.click(view.getByRole("button", { name: "취소 다시 시도" }));
  await view.findByText(W.loginCancelled);
  expect(cancel.mock.calls).toEqual([["demo"], ["demo"]]);
  expect(start).toHaveBeenCalledTimes(1);
});

test("only a cancelled response for this flow confirms cancellation", async () => {
  const source: Source = new SyntheticSource();
  const cancel = vi.spyOn(source, "cancelOAuth").mockResolvedValueOnce({ ok: true, data: { flow_id: "other", status: "cancelled" } })
    .mockResolvedValueOnce({ ok: true, data: { flow_id: "demo", status: "expired" } });
  const view = render(<OAuthForm source={source} agents={[{ id: "alpha", name: "Alpha" }]} />);
  fireEvent.input(view.getByLabelText(W.mcpRoute), { target: { value: "mail" } });
  fireEvent.click(view.getByText(W.signIn));
  fireEvent.click(await view.findByText(W.cancel));
  for (let attempt = 1; attempt <= 2; attempt++) {
    await view.findByRole("alert");
    expect(view.queryByText(W.loginCancelled)).toBeNull();
    await act(async () => { fireEvent.click(view.getByRole("button", { name: "취소 다시 시도" })); });
  }
  await view.findByText(W.loginCancelled);
  expect(cancel.mock.calls).toEqual([["demo"], ["demo"], ["demo"]]);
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

const CALLBACK_PAGE = "https://core.example.org/oauth/callback";

/** A core with a public address: it offers its callback page unless the request names another address. */
async function signInAtPublicCore() {
  const source = new SyntheticSource(), begin = source.startOAuth.bind(source);
  const start = vi.spyOn(source, "startOAuth").mockImplementation(async input => {
    const started = await begin(input);
    if (input.redirect_mode || !started.ok) return started;
    return { ...started, data: { ...started.data, redirect_mode: "server", redirect_uri: CALLBACK_PAGE, redirect_candidates: [CALLBACK_PAGE, ...started.data.redirect_candidates] } };
  });
  const view = render(<OAuthForm source={source} agents={[{ id: "alpha", name: "Alpha" }]} />);
  fireEvent.input(view.getByLabelText(W.mcpRoute), { target: { value: "mail" } });
  fireEvent.click(view.getByText(W.signIn));
  await view.findByPlaceholderText(CALLBACK_PAGE);
  return { source, start, view };
}

test("the core's callback page finishes the sign-in without a paste", async () => {
  const { source, start, view } = await signInAtPublicCore();
  expect(start.mock.calls[0][0].redirect_mode).toBeUndefined();
  await source.completeOAuth("demo", "state=demo&code=example");
  window.dispatchEvent(new Event("focus"));
  await view.findByText(W.loggedIn);
  expect(view.queryByLabelText(W.callback)).toBeNull();
});

test.each(["the callback page's address", "a loopback address"])("when the callback cannot reach the core the owner pastes %s", async pasted => {
  const { source, start, view } = await signInAtPublicCore();
  const complete = vi.spyOn(source, "completeOAuth");
  let address = CALLBACK_PAGE;
  if (pasted === "a loopback address") {
    address = "http://127.0.0.1:43123/callback";
    fireEvent.click(view.getByText(W.nextLogin));
    await view.findByPlaceholderText(address);
    expect(start.mock.calls[1][0].redirect_mode).toBe("loopback_ip");
  }
  fireEvent.input(view.getByLabelText(W.callback), { target: { value: address + "?state=demo&code=sample" } });
  fireEvent.click(view.getByText(W.finishLogin));
  await view.findByText(W.loggedIn);
  expect(complete).toHaveBeenCalledWith("demo", "state=demo&code=sample");
});

test.each(["registration_refused", "invalid_config"])("after a first try ends with %s only a refusal by the provider moves the next one to a loopback address", async code => {
  const source = new SyntheticSource(), begin = source.startOAuth.bind(source);
  const start = vi.spyOn(source, "startOAuth").mockImplementation(async input =>
    input.redirect_mode ? begin(input) : { ok: false, status: 400, detail: "registration refused", code });
  const view = render(<OAuthForm source={source} agents={[{ id: "alpha", name: "Alpha" }]} />);
  const route = view.getByLabelText(W.mcpRoute);
  fireEvent.input(route, { target: { value: "mail" } });
  fireEvent.click(view.getByText(W.signIn));
  expect((await view.findByRole("alert")).textContent).toBe("registration refused");
  fireEvent.click(view.getByText(W.signIn));
  if (code === "invalid_config") {
    await vi.waitFor(() => expect(start).toHaveBeenCalledTimes(2));
    expect(start.mock.calls[1][0].redirect_mode).toBeUndefined();
    return;
  }
  await view.findByPlaceholderText("http://127.0.0.1:43123/callback");
  fireEvent.click(view.getByText(W.cancel));
  await view.findByText(W.loginCancelled);
  fireEvent.input(route, { target: { value: "notes" } });
  fireEvent.click(view.getByText(W.signIn));
  await view.findByRole("alert");
  expect(start.mock.calls.map(([input]) => input.redirect_mode)).toEqual([undefined, "loopback_ip", undefined]);
});
