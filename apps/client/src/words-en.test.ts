import { afterEach, describe, expect, test, vi } from "vitest";
import * as activity from "./activity/words";
import { DESK_WORD } from "./model/desk";
import { RUN_LINES } from "./model/run-line";
import * as settings from "./settings-words";
import * as usage from "./usage-words";
import * as views from "./views/view-words";
import * as words from "./words";
import { en } from "./words-en";
import { approvalOf } from "../../web/src/fixtures/approvals";
import { makeTodo } from "../../web/src/test/helpers";

const HANGUL = /[\u3131-\u318e\uac00-\ud7a3]/;
/** Every leaf by its path: what a language file has to hold, and whether it is a line or builds one. */
const shape = (value: unknown, path: string): string[] =>
  value && typeof value === "object" ? Object.entries(value).flatMap(([key, each]) => shape(each, `${path}.${key}`)) : [`${path}: ${typeof value}`];
const shapes = (tables: object) => Object.entries(tables).flatMap(([name, table]) => shape(table, name)).sort();

async function openedIn(browser: string, stored: string | null = null) {
  vi.resetModules();
  vi.spyOn(navigator, "language", "get").mockReturnValue(browser);
  if (stored !== null) localStorage.setItem("lina-app:language", stored);
  const [{ LANGUAGE }, texts, time, usageText, activityText, runLine, settingsText, places, desk, viewText] = await Promise.all([
    import("./language"), import("./words"), import("./time"), import("./usage-words"), import("./activity/words"), import("./model/run-line"), import("./settings-words"), import("./model/settings-places"), import("./model/desk"), import("./views/view-words")]);
  return { LANGUAGE, texts, time, places, tables: { ...texts, ...usageText, ...viewText, A: activityText.A, RUN_LINES: runLine.RUN_LINES, DESK_WORD: desk.DESK_WORD, SETTINGS_WORD: settingsText.SETTINGS_WORD } };
}

afterEach(() => {
  vi.restoreAllMocks();
  vi.resetModules();
  localStorage.clear();
});

test("an approval that English has no words for shows the core's own, never less", async () => {
  await openedIn("en-US");
  const [{ cardOf }, { todoTitle }, { W }] = await Promise.all([import("./model/card"), import("./model/todos"), import("./words")]);
  const approval = approvalOf("find-delete"), { action, text } = approval.words;
  const item = makeTodo({ title: "find_delete", todo: { approval, options: ["approve", "reject"] } });
  expect([W.approvalApprove, HANGUL.test(action), HANGUL.test(text)]).toEqual([en.W.approvalApprove, true, true]);
  expect(todoTitle(item, undefined)).toBe(text);
  expect(cardOf(item, { rows: [item], names: new Map(), today: "2026-12-24", ticked: false })).toMatchObject({ title: action, options: [{ label: en.W.approvalApprove }, { label: en.W.approvalReject }] });
});

describe("a language file", () => {
  test("holds every key of the Korean tables, and nothing else", () => {
    // Not translated: marks, the rule on Korean text, product names, and the builders that only join words of the tables.
    const { SEP: _sep, CRUMB: _crumb, BANNED_WORDS: _banned, SERVICE_NAME: _service, serviceName: _name, reasonWord: _reason, todoWord: _todo, stateLabel: _state, runWord: _run, ...tables } = words;
    const { LANGUAGE_NAME: _own, ...translated } = en;
    expect(shapes(translated)).toEqual(shapes({ ...tables, ...usage, ...settings, ...views, A: activity.A, RUN_LINES, DESK_WORD }));
  });

  test("leaves no Korean on an English screen", async () => {
    const { tables: { BANNED_WORDS: _banned, ...tables }, time } = await openedIn("en-US");
    const args: unknown[][] = [[3, 2, 1, 0], ["a", "b", "c"], ["a", 3], [3, "a"], [{ budget: "3", used: "2", left: "1" }], [null], [0, 1], ["a", true]];
    const lines = (value: unknown): string[] => typeof value === "string" ? [value] : typeof value === "function" ? args.flatMap((each) => { try { return lines(value(...each)); } catch { return []; } })
      : value && typeof value === "object" ? Object.values(value).flatMap(lines) : [];
    const shown = [...lines(tables), ...[0, 90, 7200, 200_000].flatMap((s) => [time.ago(s), time.duration(s), time.span(s), time.until(s)]), time.dayLabel("2026-11-16")];
    expect(shown.length).toBeGreaterThan(700);
    expect(shown.filter((line) => HANGUL.test(line))).toEqual([]);
  });
});

describe("the language of the page", () => {
  test.each([
    ["en-GB", null, "en"], ["EN", null, "en"], ["ko-KR", null, "ko"], ["fr-FR", null, "ko"],
    ["en-US", "ko", "ko"], ["ko-KR", "en", "en"], ["en-US", "xx", "en"],
  ])("browser %s with %s stored shows %s", async (browser, stored, shown) => {
    const { LANGUAGE, texts } = await openedIn(browser, stored);
    expect([LANGUAGE, texts.W.save]).toEqual([shown, shown === "en" ? "Save" : "저장"]);
  });

  test("dates, spans and numbers follow it", async () => {
    const { time, tables } = await openedIn("en-US");
    const at = new Date(2026, 10, 16, 3, 30).getTime() / 1000;
    expect([time.dateClock(at), time.dayLabel("2026-11-01"), time.ago(86_400), time.ago(2 * 86_400), time.until(7200), time.duration(30)])
      .toEqual(["Nov 16, 03:30", "Nov 1", "1 day ago", "2 days ago", "in 2 hr", "Started 1 min ago"]);
    expect([tables.A.tokenCount(12_345), tables.A.tokenCount(1), tables.W.talkDate(3, 2, 2025)]).toEqual(["12,345 tokens", "1 token", "Mar 2, 2025"]);
    expect([tables.W.quotaLeft(0.3, null), tables.W.quotaLeft(40, "in 2 hr"), tables.W.quotaSpent(null)]).toEqual(["1% left", "40% left · Resets in 2 hr", "Used up"]);
  });
});

describe("settings search in English", () => {
  const find = async (query: string) => {
    const { places: { findPlaces, settingPlaces } } = await openedIn("en-US");
    const agent = { id: "ag-1", name: "리나", specialty: "" } as unknown as Parameters<typeof settingPlaces>[0]["agents"][number];
    return findPlaces(settingPlaces({ settings: {}, agents: [agent], connections: [], devices: undefined, scenarios: [] }), query).map(({ title, to }) => [title, to.name === "setting" ? to.page : to.name]);
  };

  test.each([
    ["notifications", "Notifications", "alerts"], ["token", "Usage", "usage"], ["connector", "Connections", "connections"], ["repeat", "Recurring work", "talk"], ["undo", "History", "history"], ["computer", "Devices", "devices"], ["quota", "Subscription accounts", "accounts"], ["coding tool", "Default coding tool", "default-runner"], ["coding tools", "Default coding tool", "default-runner"],
    ["알람", "Notifications", "alerts"], ["알림", "Notifications", "alerts"], ["비용", "Usage", "usage"], ["커넥터", "Connections", "connections"], ["매일", "Recurring work", "talk"], ["쿼터", "Subscription accounts", "accounts"], ["budget", "Spending limits", "advanced"], ["지출 상한", "Spending limits", "advanced"], ["기본 실행 도구", "Default coding tool", "default-runner"], ["언어", "Language", "language"],
  ])("%s leads to %s", async (query, title, place) => {
    expect((await find(query))[0]).toEqual([title, place]);
  });

  test("an agent's own name is not translated", async () => {
    expect(await find("리나")).toContainEqual(["리나", "agent/ag-1"]);
  });
});
