import { act, cleanup, fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "./app";
import { Store } from "../../client/src/data/store";
import { SyntheticSource, type SettingsScript } from "./data/synthetic-source";
import { modelGroups, pickModel } from "../../client/src/model/settings";
import { setWide } from "./test/helpers";
import { W } from "../../client/src/words";

async function openUses(settings: SettingsScript | null = null) {
  setWide(false);
  window.history.replaceState(null, "", "/app/#/settings/models");
  const source = new SyntheticSource({ settings });
  const write = vi.spyOn(source, "patchModelUses");
  const store = new Store(source);
  const app = render(<App store={store} />);
  await app.findByTestId("model-use-embedding");
  await waitFor(() => expect(store.status("settingsModels")).toBe("ok"));
  const row = (use: string) => within(app.getByTestId(`model-use-${use}`));
  const model = (use: string) => row(use).getByRole<HTMLSelectElement>("combobox", { name: new RegExp(`${W.model}$`) });
  const effort = (use: string) => row(use).getByRole<HTMLSelectElement>("combobox", { name: new RegExp(`${W.effort}$`) });
  const form = within(app.getByTestId("model-uses")), saveButton = () => form.getByRole<HTMLButtonElement>("button", { name: W.save });
  const save = () => fireEvent.click(saveButton()), saved = () => waitFor(() => expect(form.queryByRole("button", { name: W.undo })).toBeNull());
  return { app, store, source, write, form, model, effort, saveButton, save, saved };
}

afterEach(async () => {
  await act(async () => cleanup());
  vi.restoreAllMocks();
});

test("provider choices save one use at the shared revision and clearing a size leaves the goal intact", async () => {
  const { app, store, source, write, model, effort, saveButton, save, saved } = await openUses();
  expect(app.getByTestId("model-gateway").textContent).toContain(W.connected);
  const models = source.scene.settings.models;
  expect(Array.from(model("goal").querySelectorAll("optgroup"), (group) => group.label)).toEqual(modelGroups(models).map((group) => group.name));
  const first = pickModel(models[0]), second = pickModel(models[1]);
  const revision = () => store.get("settings")?.revision.id;
  const initial = revision();
  fireEvent.change(model("goal"), { target: { value: first } });
  expect(saveButton().disabled).toBe(true);
  fireEvent.change(effort("goal"), { target: { value: "max" } });
  save();
  await saved();
  expect(write).toHaveBeenCalledExactlyOnceWith({ goal: { model: first, reasoning_effort: "max" } }, initial);
  expect(revision()).not.toBe(initial);
  const next = revision();
  fireEvent.change(model("S"), { target: { value: second } });
  fireEvent.change(effort("S"), { target: { value: "low" } });
  save();
  await saved();
  expect(write).toHaveBeenLastCalledWith({ subagent: { S: { model: second, reasoning_effort: "low" } } }, next);
  expect(model("S").value).toBe(second);
  const latest = revision();
  fireEvent.change(model("S"), { target: { value: "" } });
  save();
  await saved();
  expect(write).toHaveBeenLastCalledWith({ subagent: { S: null } }, latest);
  expect([model("S").value, model("goal").value, effort("goal").value]).toEqual(["", first, "max"]);
});

test("one save sends every changed use in one write and leaves the others out", async () => {
  const { store, source, write, model, effort, saveButton, save, saved } = await openUses();
  const [first, second] = source.scene.settings.models.map(pickModel), revision = store.get("settings")?.revision.id;
  fireEvent.change(model("goal"), { target: { value: first } });
  fireEvent.change(effort("goal"), { target: { value: "high" } });
  fireEvent.change(model("M"), { target: { value: second } });
  expect(saveButton().disabled).toBe(true);
  fireEvent.change(effort("M"), { target: { value: "low" } });
  fireEvent.change(model("L"), { target: { value: second } });
  fireEvent.change(model("L"), { target: { value: "" } });
  save();
  await saved();
  expect(write).toHaveBeenCalledExactlyOnceWith({ goal: { model: first, reasoning_effort: "high" }, subagent: { M: { model: second, reasoning_effort: "low" } } }, revision);
  expect([model("goal").value, model("M").value, model("L").value]).toEqual([first, second, ""]);
});

test("embedding is only a name and a read-only device cannot edit any use", async () => {
  const { app, store, model, effort, write } = await openUses("readonly");
  const embedding = app.getByTestId("model-use-embedding");
  expect(embedding.textContent).toContain(store.get("modelUses")?.uses.embedding.model);
  expect(embedding.querySelector("select,input,button,a")).toBeNull();
  for (const use of ["goal", "S", "M", "L"]) {
    expect(model(use).disabled).toBe(true);
    expect(effort(use).disabled).toBe(true);
  }
  expect(write).not.toHaveBeenCalled();
});

test("a failed gateway read with cached models does not claim a connection", async () => {
  const { app, model } = await openUses("models-down");
  expect(app.getByTestId("model-gateway").textContent).toContain(W.readFailed());
  expect(model("goal").disabled).toBe(true);
});

test("validation and a lost save keep the draft, and mine is saved again only when chosen", async () => {
  const { app, store, source, write, form, model, effort, save } = await openUses("stale");
  const before = store.get("settings")?.revision.id;
  const selected = pickModel(source.scene.settings.models[0]);
  write.mockResolvedValueOnce({ ok: false, status: 422, detail: "unsupported effort" });
  fireEvent.change(model("L"), { target: { value: selected } });
  fireEvent.change(effort("L"), { target: { value: "high" } });
  save();
  expect((await form.findByRole("alert")).textContent).toBe("unsupported effort");
  expect(model("L").value).toBe(selected);
  fireEvent.change(effort("L"), { target: { value: "low" } });
  save();
  await waitFor(() => expect(app.getByTestId("toast").textContent).toBe(W.settingsStale));
  expect(store.get("settings")?.revision.id).not.toBe(before);
  await waitFor(() => expect(form.getByTestId("model-uses-save-mine")).toBeTruthy());
  expect([model("L").value, effort("L").value]).toEqual([selected, "low"]);
  expect(write).toHaveBeenCalledTimes(2);
  const latest = store.get("settings")?.revision.id;
  fireEvent.click(form.getByTestId("model-uses-save-mine"));
  await waitFor(() => expect(form.queryByTestId("model-uses-save-mine")).toBeNull());
  expect(write).toHaveBeenLastCalledWith({ subagent: { L: { model: selected, reasoning_effort: "low" } } }, latest);
  expect([model("L").value, effort("L").value]).toEqual([selected, "low"]);
});

test("taking the saved choice after a lost save writes nothing", async () => {
  const { source, write, form, model, effort, save } = await openUses("stale");
  fireEvent.change(model("L"), { target: { value: pickModel(source.scene.settings.models[0]) } });
  fireEvent.change(effort("L"), { target: { value: "high" } });
  save();
  fireEvent.click(await form.findByTestId("model-uses-use-saved"));
  await waitFor(() => expect(form.queryByTestId("model-uses-use-saved")).toBeNull());
  expect(model("L").value).toBe("");
  expect(write).toHaveBeenCalledTimes(1);
});
