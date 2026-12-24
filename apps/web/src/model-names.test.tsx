import { cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, describe, expect, test, vi } from "vitest";
import type { AgentTalkHistory, RouteName, Routes } from "../../client/src/api/client";
import type { AgentTalkResult, ReadResult } from "../../client/src/data/source";
import { GOAL_TAB_WORD, W } from "../../client/src/words";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp, openGoalTab, sendTalk } from "./test/helpers";

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

const NAME = "zanzibar-9", KEYS = ["model", "requested_model", "served_model"];

/** Every record of an answer names the model that made it, also where the contract has no field for it yet. */
function named<T>(value: T): T {
  if (Array.isArray(value)) return value.map(named) as T;
  if (typeof value !== "object" || value === null) return value;
  return { ...Object.fromEntries(Object.entries(value).map(([key, each]) => [key, named(each)])), ...Object.fromEntries(KEYS.map((key) => [key, NAME])) } as T;
}
const answered = <T,>(result: ReadResult<T>): ReadResult<T> => (result.kind === "data" ? { ...result, data: named(result.data) } : result);

class NamedSource extends SyntheticSource {
  constructor() {
    super({ now: Math.floor(Date.now() / 1000) });
    for (const row of this.scene.rows) if (row.kind === "goal") Object.assign(row.goal, { workers: [{ kit: "worker", model: NAME, node: this.scene.devices.nodes[0].name }] });
  }
  override async read<N extends RouteName>(name: N, id?: string): Promise<ReadResult<Routes[N]>> {
    const result = await super.read(name, id);
    if (name === "agentUsage" && result.kind === "data") {
      const sums = { today: 10, week: 20, month: 30, unmeasured: { today: 1, week: 1, month: 1 }, failed: { today: 1, week: 1, month: 1 } };
      const usage = { ...(result.data as Routes["agentUsage"]), total: sums, agents: [{ agent: this.scene.agents.agents[0].id, ...sums }], purposes: [{ purpose: "turn", ...sums }] };
      return answered({ ...result, data: { ...usage, models: [sums] } }) as ReadResult<Routes[N]>;
    }
    return ["item", "items", "agentUsage"].includes(name) ? answered(result) : result;
  }
  override async agentTalkHistory(agent: string) { return answered(await super.agentTalkHistory(agent)) as ReadResult<AgentTalkHistory>; }
  override async itemTalkHistory(id: string) { return answered(await super.itemTalkHistory(id)) as ReadResult<AgentTalkHistory>; }
  override async agentTalk(...args: Parameters<SyntheticSource["agentTalk"]>): Promise<AgentTalkResult> {
    const result = await super.agentTalk(...args);
    if (!result.ok) return result;
    return { ok: true, events: (async function* () { for await (const event of result.events) yield { ...event, data: named(event.data) } as typeof event; })() };
  }
}

/** Where the page says the name: in a text, in an attribute such as a title or an accessible name, or in a field. */
function places(): string[] {
  return [document.documentElement, ...document.documentElement.querySelectorAll("*")].flatMap((element) => {
    const at = `${element.tagName.toLowerCase()}${element.getAttribute("class") ? `.${element.getAttribute("class")!.trim().replace(/\s+/g, ".")}` : ""}`;
    const own = [...element.childNodes].filter((node) => node.nodeType === Node.TEXT_NODE).map((node) => node.nodeValue ?? "").join("");
    const said = [["text", own], ...[...element.attributes].map(({ name, value }) => [name, value]), ["value", (element as HTMLInputElement).value]];
    return said.filter(([, text]) => typeof text === "string" && text.includes("zanzibar")).map(([where, text]) => `${at} ${where}: ${text}`);
  });
}

describe("no screen says which model answered", () => {
  test.each([true, false])("a conversation, its history and a new answer (wide %s)", async (wide) => {
    const source = new NamedSource(), view = await openApp("#/talk/ag-1", { source, wide }), chat = await view.findByTestId("agent-talk");
    await waitFor(() => expect(within(chat).getAllByTestId("talk-reply").length).toBeGreaterThan(0));
    const before = within(chat).getAllByTestId("talk-reply").length;
    expect(places()).toEqual([]);
    sendTalk(chat, "지금 어디까지 했어요?");
    await waitFor(() => expect(within(chat).getAllByTestId("talk-reply").length).toBeGreaterThan(before));
    expect(places()).toEqual([]);
    await waitFor(() => expect(within(chat).queryByTestId("talk-live")).toBeNull(), { timeout: 10_000 });
    expect(places()).toEqual([]);
  });

  test.each([true, false])("a goal with its workers and its conversation (wide %s)", async (wide) => {
    const view = await openApp("#/goals/G1", { source: new NamedSource(), wide });
    for (const tab of Object.keys(GOAL_TAB_WORD) as (keyof typeof GOAL_TAB_WORD)[]) {
      await openGoalTab(view, tab);
      expect(places(), tab).toEqual([]);
    }
  });

  test.each([true, false])("the usage page (wide %s)", async (wide) => {
    const view = await openApp("#/settings/usage", { source: new NamedSource(), wide });
    await view.findByTestId("usage-agent");
    expect(places()).toEqual([]);
  });
});

describe("no settings page names a saved model", () => {
  const pages = ["", "/agents", "/agent/ag-1", "/accounts", "/usage", "/connections", "/devices", "/history", "/advanced", "/default-runner", "/runner/codex", "/runner/codex/effort"];
  test.each(pages.flatMap((page) => [[page, true], [page, false]] as const))("#/settings%s (wide %s)", async (page, wide) => {
    const source = new NamedSource(), value = `openai/${NAME}`;
    expect(source.settingsPatchedElsewhere({ worker: { runners: { codex: { model: value, fallback_model: value } }, models: { fallback: value } } })).toMatchObject({ ok: true });
    for (const agent of source.scene.agents.agents) agent.model = value;
    const view = await openApp(`#/settings${page}`, { source, wide });
    await waitFor(() => expect(["settings", "settingsModels", "agents"].map((name) => view.store.status(name as "agents"))).toEqual(["ok", "ok", "ok"]));
    if (page === "/history") await view.findAllByTestId("history-row");
    if (page === "/agent/ag-1") await view.findByLabelText(W.effort);
    expect(places()).toEqual([]);
  });
});

test.each([["#/talk/ag-1", true], ["#/talk/ag-1", false], ["#/talk/ag-1/settings", true], ["#/talk/ag-1/settings", false], ["#/goals/G1", true], ["#/goals/G1", false]] as const)("no control of the conversation at %s chooses a model (wide %s)", async (hash, wide) => {
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), patch = vi.spyOn(source, "patchAgent"), settings = vi.spyOn(source, "patchSettings");
  const view = await openApp(hash, { source, wide }), ids = source.scene.settings.models.map(({ id }) => id);
  if (hash.endsWith("settings")) await view.findByLabelText(W.effort);
  else if (hash.startsWith("#/talk")) await view.findByRole("textbox", { name: W.talkField });
  const all = () => [...document.querySelectorAll<HTMLElement>("button, a, select, option, input, textarea, [role=radio], [role=option], [role=menuitem], [role=combobox], [role=switch]")];
  const says = (each: HTMLElement) => [each.textContent, each.getAttribute("aria-label"), each.title, each.getAttribute("name"), (each as HTMLInputElement).value, each.closest("label")?.firstChild?.textContent].filter(Boolean).join(" ");
  const choosing = () => all().map(says).filter((text) => /모델|model/i.test(text) || ids.some((id) => text.includes(id)));
  expect(all().length).toBeGreaterThan(0);
  expect(choosing()).toEqual([]);
  const opens = () => [...document.querySelectorAll<HTMLElement>("[aria-expanded=false], [aria-haspopup], .agent-talk-form button[type=button]")].filter((each) => !each.closest(".rail, .tab-bar"));
  for (const each of opens()) if (each.isConnected) { fireEvent.click(each); expect(choosing()).toEqual([]); }
  expect([...patch.mock.calls, ...settings.mock.calls].filter((call) => JSON.stringify(call).includes("model"))).toEqual([]);
});
