import { act, cleanup, fireEvent, render } from "@testing-library/preact";
import type { ComponentChildren } from "preact";
import { afterEach, expect, test, vi } from "vitest";
import { HttpSource } from "../../client/src/data/http-source";
import type { Source } from "../../client/src/data/source";
import { Store } from "../../client/src/data/store";
import { SyntheticSource } from "./data/synthetic-source";
import { buildModel } from "../../client/src/model";
import { interleave, uniqueArticles } from "../../client/src/model/feed";
import { articleHref, FeedArticle, FeedScreen } from "./screens/feed";
import { ScenarioCatalog, ScenarioDetail, ScenarioEntry, ScenarioRow } from "./screens/scenarios";
import { Ctx } from "./ui/parts";
import { FEED_WORD as F, SCENARIO_WORD as S, SEP, W } from "../../client/src/words";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  localStorage.removeItem("feed.view");
  window.history.replaceState(null, "", "/app/");
});

function shell(source: Source, store = new Store(source)) {
  const model = buildModel(store.input(), 0);
  return (children: ComponentChildren) => <Ctx.Provider value={{
    store, model, now: 0, wide: true, selected: null, label: null, forgetDevice: null, reload: async () => "failed",
  }}>{children}</Ctx.Provider>;
}

test.each(["timeline", "articles"] as const)("%s keeps Feed and World reads out of the shared cache (#1949, #1635)", async view => {
  const source = new HttpSource("web"), store = new Store(source), wrap = shell(source, store);
  const feed = vi.spyOn(source, "readFeed"), world = vi.spyOn(source, "readTimeline");
  const readRoute = vi.spyOn(source, "read"), getCached = vi.spyOn(store, "get");
  const write = vi.spyOn(Storage.prototype, "setItem"), read = vi.spyOn(Storage.prototype, "getItem");
  render(wrap(<FeedScreen view={view} />));
  await act(async () => {});
  expect(feed).toHaveBeenCalledTimes(1);
  expect(await feed.mock.results[0].value).toEqual({ kind: "unbuilt", issue: "lina#807" });
  expect(world).toHaveBeenCalledTimes(view === "timeline" ? 1 : 0);
  if (view === "timeline") expect(await world.mock.results[0].value).toEqual({ kind: "unbuilt", issue: "lina#338" });
  expect(readRoute).not.toHaveBeenCalled();
  expect(getCached).not.toHaveBeenCalled();
  expect(store.version).toBe(0);
  expect(read.mock.calls.every(([key]) => key === "feed.view")).toBe(true);
  expect(write.mock.calls).toEqual([["feed.view", view]]);
});

test("HTTP has no Feed or Timeline responses or requests", async () => {
  const fetch = vi.fn();
  vi.stubGlobal("fetch", fetch);
  const source = new HttpSource("web");
  expect(await Promise.all([source.readFeed(), source.readTimeline()]))
    .toEqual(["lina#807", "lina#338"].map(issue => ({ kind: "unbuilt", issue })));
  const wrap = shell(source);
  const screen = render(wrap(<>
    <FeedScreen />
    <FeedArticle id="id" />
  </>));
  expect(screen.getByTestId("screen-feed").textContent).toBe(F.timeline + F.articles + W.loading);
  expect(screen.getByTestId("screen-feed-article").textContent).toBe(W.loading);
  await act(async () => {});
  expect(screen.getByTestId("screen-feed").textContent).toBe(F.timeline + F.articles + F.unbuilt);
  expect(screen.getByTestId("screen-feed-article").textContent).toBe(F.unbuilt);
  expect(screen.container.querySelector("a, img, .feed-post")).toBeNull();
  expect(fetch).not.toHaveBeenCalled();
});

test("only synthetic serves the Feed and daily posts, keeping scenarios unbuilt and reads local", async () => {
  const fetch = vi.fn();
  vi.stubGlobal("fetch", fetch);
  const now = 1800000000, source = new SyntheticSource({ now, newPosts: true });
  expect(await Promise.all([source.readScenarios(), source.readScenario("id")]))
    .toEqual(["lina#852", "lina#852"].map(issue => ({ kind: "unbuilt", issue })));
  const feed = await source.readFeed(), timeline = await source.readTimeline();
  if (feed.kind !== "data" || timeline.kind !== "data") throw new Error("Missing synthetic Feed");
  const stories = uniqueArticles(feed.data), posts = interleave(stories, timeline.data.posts);
  expect(stories.length).toBeGreaterThanOrEqual(6);
  expect(stories.length).toBeLessThanOrEqual(8);
  expect(stories.some(item => item.shares.length)).toBe(true);
  expect(posts.length).toBeGreaterThanOrEqual(12);
  expect(posts.length).toBeLessThanOrEqual(20);
  expect(posts.every(post => post.postedAt <= now && source.scene.agents.agents.some(a => a.id === post.agent))).toBe(true);
  const wrap = shell(source);
  const screen = render(wrap(<><ScenarioCatalog /><ScenarioDetail id="id" /></>));
  await act(async () => {});
  expect(screen.getByTestId("screen-scenarios").textContent).toBe(W.empty);
  expect(screen.getByTestId("screen-scenario").textContent).toBe(W.empty + S.start);
  expect(screen.getByRole("button", { name: S.start }).hasAttribute("disabled")).toBe(true);
  expect(screen.container.querySelector("a, img, .scenario-list")).toBeNull();
  screen.rerender(wrap(<FeedScreen view="timeline" />));
  await act(async () => {});
  const shares = stories.reduce((sum, item) => sum + item.shares.length, 0);
  expect(screen.container.querySelectorAll(".feed-post")).toHaveLength(posts.length + shares);
  fireEvent.click(screen.getByRole("button", { name: F.newPosts }));
  expect(screen.queryByText(F.newPosts)).toBeNull();
  screen.rerender(wrap(<FeedScreen view="articles" />));
  expect(screen.getByText(F.since)).toBeTruthy();
  screen.rerender(wrap(<FeedArticle id={stories[0].id} />));
  await act(async () => {});
  expect(screen.container.querySelectorAll(".feed-copy u")).toHaveLength(1);
  expect(screen.container.querySelector(".feed-comment > div")?.textContent).toBeTruthy();
  expect(screen.queryByRole("textbox")).toBeNull();
  expect(screen.queryByRole("button", { name: F.unmark })).toBeNull();
  fireEvent.click(screen.container.querySelector(".feed-copy")!);
  fireEvent.click(screen.getByRole("button", { name: F.unmark }));
  fireEvent.click(screen.getAllByText(F.note)[0]);
  fireEvent.input(screen.getByRole("textbox"), { target: { value: "다시 듣기" } });
  fireEvent.click(screen.getByRole("button", { name: W.save }));
  screen.rerender(wrap(<FeedScreen view="timeline" />));
  await act(async () => {});
  expect(screen.queryByText(F.newPosts)).toBeNull();
  screen.rerender(wrap(<FeedArticle id={stories[0].id} />));
  await act(async () => {});
  expect(screen.container.querySelector("u")).toBeNull();
  expect(screen.getByText("다시 듣기")).toBeTruthy();
  expect(fetch).not.toHaveBeenCalled();
});

test("an unsaved memo survives leaving the article, and only Save replaces the saved one", async () => {
  const source = new SyntheticSource({ now: 1800000000 }), wrap = shell(source);
  const feed = await source.readFeed();
  if (feed.kind !== "data") throw new Error("Missing synthetic Feed");
  const id = feed.data[0].id, screen = render(wrap(<FeedArticle id={id} />));
  await act(async () => {});
  const comment = () => screen.container.querySelector(".feed-comment > div")?.textContent;
  const memo = () => screen.getAllByText(F.note)[0];
  const saved = comment();
  expect(saved).toBeTruthy();
  fireEvent.click(memo());
  fireEvent.input(screen.getByRole("textbox"), { target: { value: "쓰다 만 메모" } });
  for (const other of [<FeedScreen view="timeline" />, <FeedArticle id="none" />]) {
    screen.rerender(wrap(other));
    await act(async () => {});
    screen.rerender(wrap(<FeedArticle id={id} />));
    await act(async () => {});
    expect(screen.getByDisplayValue("쓰다 만 메모")).toBe(screen.getByRole("textbox"));
    expect(document.activeElement).toBe(document.body);
  }
  fireEvent.click(screen.getByRole("button", { name: W.cancel }));
  expect(screen.queryByRole("textbox")).toBeNull();
  expect(comment()).toBe(saved);
  fireEvent.click(memo());
  fireEvent.input(screen.getByRole("textbox"), { target: { value: " " } });
  fireEvent.click(screen.getByRole("button", { name: W.save }));
  expect(comment()).toBeUndefined();
});

test("a memo opened and left untouched closes, on the page and after leaving the article", async () => {
  const source = new SyntheticSource({ now: 1800000000 }), wrap = shell(source);
  const feed = await source.readFeed();
  if (feed.kind !== "data") throw new Error("Missing synthetic Feed");
  const id = feed.data[0].id, screen = render(wrap(<FeedArticle id={id} />));
  await act(async () => {});
  const memos = () => screen.getAllByText(F.note), disclosure = () => memos()[0].closest("details")!;
  // The saved memo of the first paragraph is on the page, but its editor is not.
  expect(screen.container.querySelector(".feed-comment > div")?.textContent).toBeTruthy();
  expect(disclosure().open).toBe(false);
  for (const memo of [0, 1]) {
    fireEvent.click(screen.container.querySelectorAll(".feed-copy")[memo]);
    fireEvent.click(memos()[memo]);
    expect(memos()[memo].closest("details")!.open).toBe(true);
  }
  expect(screen.getAllByRole("textbox")).toHaveLength(1);
  screen.rerender(wrap(<FeedScreen view="timeline" />));
  await act(async () => {});
  screen.rerender(wrap(<FeedArticle id={id} />));
  await act(async () => {});
  expect(screen.queryByRole("textbox")).toBeNull();
  fireEvent.click(screen.container.querySelectorAll(".feed-copy")[1]);
  fireEvent.click(memos()[1]);
  fireEvent.click(screen.container.querySelector(".feed-reader h2")!);
  expect(screen.queryByRole("textbox")).toBeNull();
});

test("a press whose release never arrives does not stop the keyboard from selecting a paragraph", async () => {
  const source = new SyntheticSource({ now: 1800000000 });
  const feed = await source.readFeed();
  if (feed.kind !== "data") throw new Error("Missing synthetic Feed");
  const screen = render(shell(source)(<FeedArticle id={feed.data[0].id} />));
  await act(async () => {});
  const copies = Array.from(screen.container.querySelectorAll(".feed-copy"));
  const selected = () => copies.map(copy => copy.closest("section")!.hasAttribute("data-selected")).indexOf(true);
  fireEvent.mouseDown(copies[0]);
  fireEvent.focusIn(copies[0]);
  expect(selected()).toBe(-1);
  fireEvent.keyDown(copies[0], { key: "Tab" });
  fireEvent.focusIn(copies[1]);
  expect(selected()).toBe(1);
  // A right press waits as well: its menu opens on the text the person pressed.
  fireEvent.mouseDown(copies[0], { button: 2 });
  fireEvent.focusIn(copies[0]);
  expect(selected()).toBe(1);
  fireEvent.contextMenu(copies[0]);
  fireEvent.focusIn(copies[0]);
  expect(selected()).toBe(0);
  fireEvent.mouseDown(copies[0]);
  fireEvent.blur(window);
  fireEvent.focusIn(copies[1]);
  expect(selected()).toBe(1);
});

test("the timeline names the read it is still missing beside the posts it has", async () => {
  const unbuilt = { kind: "unbuilt", issue: "lina#807" } as const, pending = new Promise<never>(() => {});
  for (const [read, label] of [["readFeed", F.articles], ["readTimeline", F.posts]] as const) {
    for (const [answer, state] of [[pending, W.loading], [Promise.resolve(unbuilt), F.unbuilt]] as const) {
      const source = new SyntheticSource({ now: 1800000000 });
      vi.spyOn(source, read).mockReturnValue(answer);
      const screen = render(shell(source)(<FeedScreen view="timeline" />));
      await act(async () => {});
      expect(screen.container.querySelectorAll(".feed-post").length).toBeGreaterThan(0);
      expect(Array.from(screen.container.querySelectorAll(".feed-scroll > .empty"), line => line.textContent)).toEqual([label + SEP + state]);
      cleanup();
    }
  }
  const screen = render(shell(new SyntheticSource())(<FeedScreen view="timeline" />));
  await act(async () => {});
  expect(screen.container.querySelector(".empty")).toBeNull();
});

test("an unknown article and an empty Feed each say so", async () => {
  const source = new SyntheticSource(), wrap = shell(source), screen = render(wrap(<FeedArticle id="none" />));
  await act(async () => {});
  expect(screen.getByTestId("screen-feed-article").textContent).toBe(W.notFound);
  vi.spyOn(source, "readFeed").mockResolvedValue({ kind: "data", data: [] });
  screen.rerender(wrap(<FeedScreen view="articles" />));
  await act(async () => {});
  expect(screen.getByLabelText(F.articles).textContent).toBe(W.empty);
});

test("older days fold with their count until the person or an open article unfolds them", async () => {
  const source = new SyntheticSource({ now: new Date(2027, 0, 15, 17).getTime() / 1000 }), wrap = shell(source);
  const feed = await source.readFeed();
  if (feed.kind !== "data") throw new Error("Missing synthetic Feed");
  const oldest = uniqueArticles(feed.data).at(-1)!, screen = render(wrap(<FeedScreen view="articles" />));
  await act(async () => {});
  const day = (name: string) => screen.getByRole("heading", { name }).closest("details");
  expect(day(feed.data[0].day)).toBeNull();
  const folded = day(oldest.day)!;
  expect(folded.open).toBe(false);
  expect(folded.querySelector("small")?.textContent).toBe(String(folded.querySelectorAll(".feed-story").length));
  screen.rerender(wrap(<FeedArticle id={oldest.id} />));
  await act(async () => {});
  expect(day(oldest.day)!.open).toBe(true);
  screen.rerender(wrap(<FeedScreen view="articles" />));
  await act(async () => {});
  expect(day(oldest.day)!.open).toBe(false);
  fireEvent.click(day(oldest.day)!.querySelector("summary")!);
  screen.rerender(wrap(<FeedScreen view="timeline" />));
  screen.rerender(wrap(<FeedScreen view="articles" />));
  await act(async () => {});
  expect(day(oldest.day)!.open).toBe(true);
  // A day the person folded still shows the article they open next, and stays theirs to fold.
  fireEvent.click(day(oldest.day)!.querySelector("summary")!);
  expect(day(oldest.day)!.open).toBe(false);
  const sameDay = uniqueArticles(feed.data).filter(item => item.day === oldest.day);
  expect(sameDay.length).toBeGreaterThan(1);
  for (const item of sameDay) {
    screen.rerender(wrap(<FeedArticle id={item.id} />));
    await act(async () => {});
    expect(day(oldest.day)!.open).toBe(true);
    fireEvent.click(day(oldest.day)!.querySelector("summary")!);
    expect(day(oldest.day)!.open).toBe(false);
  }
});

test("both Feed views use the same reading address with one encoded id segment", () => {
  expect(articleHref("id")).toBe("#/feed/a/id");
  expect(articleHref("a/b")).toBe("#/feed/a/a%2Fb");
});

test("Feed replaces its address and remembers both list positions across view changes and reader visits", async () => {
  window.history.replaceState(null, "", "/app/#/feed");
  const push = vi.spyOn(window.history, "pushState");
  const source = new HttpSource("web"), wrap = shell(source), timeline = vi.spyOn(source, "readTimeline");
  const screen = render(wrap(<FeedScreen view="timeline" />));
  await act(async () => {});
  const scroll = (name: string, top: number) => {
    const list = screen.getByLabelText(name);
    list.scrollTop = top;
    fireEvent.scroll(list);
  };
  expect(screen.getByRole("radio", { name: F.timeline }).getAttribute("aria-checked")).toBe("true");
  scroll(F.timeline, 82);
  fireEvent.click(screen.getByRole("radio", { name: F.articles }));
  expect(location.hash).toBe("#/feed?view=articles");
  screen.rerender(wrap(<FeedScreen view="articles" />));
  expect(screen.getByLabelText(F.articles).scrollTop).toBe(0);
  await act(async () => {});
  expect(screen.getByLabelText(F.articles).textContent).toBe(F.unbuilt);
  expect(screen.getAllByRole("radio")).toHaveLength(2);
  scroll(F.articles, 37);
  screen.rerender(wrap(<FeedArticle id="id" />));
  expect(screen.queryByRole("radio", { name: F.timeline })).toBeNull();
  screen.rerender(wrap(<FeedScreen view="articles" />));
  await act(async () => {});
  expect(timeline).toHaveBeenCalledTimes(1);
  expect(screen.getByLabelText(F.articles).scrollTop).toBe(37);
  fireEvent.click(screen.getByRole("radio", { name: F.timeline }));
  expect(location.hash).toBe("#/feed");
  screen.rerender(wrap(<FeedScreen view="timeline" />));
  await act(async () => {});
  expect(screen.getByLabelText(F.timeline).scrollTop).toBe(82);
  expect(push).not.toHaveBeenCalled();
});

test("Feed remembers the device choice, gives explicit views priority and accepts arrow keys", async () => {
  localStorage.setItem("feed.view", "articles");
  const wrap = shell(new SyntheticSource());
  const screen = render(wrap(<FeedScreen />));
  const group = screen.getByRole("radiogroup", { name: F.view });
  expect(screen.getByRole("radio", { name: F.articles }).getAttribute("aria-checked")).toBe("true");
  fireEvent.keyDown(group.querySelector('[aria-checked="true"]')!, { key: "ArrowLeft" });
  expect(localStorage.getItem("feed.view")).toBe("timeline");
  screen.rerender(wrap(<FeedScreen view="timeline" />));
  expect(document.activeElement).toBe(screen.getByRole("radio", { name: F.timeline }));
  screen.rerender(wrap(<FeedScreen view="articles" />));
  expect(localStorage.getItem("feed.view")).toBe("articles");
  await act(async () => {});
});

test("interleave changes chronology only to separate adjacent daily posts while articles remain", () => {
  const dates = (...times: number[]) => times.map(postedAt => ({ postedAt }));
  const articles = dates(2, 6, 4, 5, 1, 3), daily = dates(8, 9, 7);
  expect(interleave(articles, daily)).toEqual(dates(9, 6, 8, 5, 7, 4, 3, 2, 1));
  expect(interleave(dates(8, 6, 4), dates(9, 7, 5, 1))).toEqual(dates(9, 8, 7, 6, 5, 4, 1));
  expect(interleave([], daily)).toEqual(dates(9, 8, 7));
  expect(interleave(dates(10, 1), daily)).toEqual(dates(10, 9, 1, 8, 7));
  expect(daily).toEqual(dates(8, 9, 7));
});

test("the catalog lists only returned scenarios and tells loading, none saved and no match apart", async () => {
  const source = new SyntheticSource();
  const official = [
    { id: "a/b", name: "주간 정산", mine: false, inputs: ["제작비 Data.csv", "영수증"] },
    { id: "two", name: "설문 분석", mine: false, inputs: ["설문 응답"] },
  ];
  const read = vi.spyOn(source, "readScenarios").mockResolvedValue({ kind: "data", data: official });
  const screen = render(shell(source)(<ScenarioCatalog />));
  const catalog = screen.getByTestId("screen-scenarios");
  expect(catalog.textContent).toBe(W.loading);
  await act(async () => {});
  expect(screen.queryByText(W.loading)).toBeNull();
  expect(screen.getByText(S.none)).toBeTruthy();
  expect(screen.getByRole("heading").textContent).toBe(`${S.official}2`);
  const rows = () => screen.queryAllByRole("link").map(row => [row.getAttribute("href"), row.textContent]);
  expect(rows()).toEqual([
    ["#/scenarios/a%2Fb", "주간 정산제작비 Data.csv · 영수증"], ["#/scenarios/two", "설문 분석설문 응답"],
  ]);
  fireEvent.input(screen.getByRole("searchbox", { name: S.search }), { target: { value: " 영수증 " } });
  expect(rows()).toHaveLength(1);
  expect(screen.queryByText(S.none)).toBeNull();
  fireEvent.input(screen.getByRole("searchbox"), { target: { value: "data.CSV" } });
  expect(rows().map(([address]) => address)).toEqual(["#/scenarios/a%2Fb"]);
  fireEvent.input(screen.getByRole("searchbox"), { target: { value: "없는 이름" } });
  expect(catalog.textContent).toBe(W.searchNone + W.searchClear);
  expect(screen.getByRole("status").textContent).toBe(W.searchNone);
  fireEvent.click(screen.getByRole("button", { name: W.searchClear }));
  expect(rows()).toHaveLength(2);
  expect(document.activeElement).toBe(screen.getByRole("searchbox"));
  screen.unmount();

  read.mockResolvedValue({ kind: "data", data: [...official, { id: "mine", name: "저녁 일정", mine: true, inputs: ["취재 일정"] }] });
  const saved = render(shell(source)(<ScenarioCatalog />));
  await act(async () => {});
  expect(saved.queryByText(S.none)).toBeNull();
  expect(saved.getAllByRole("heading").map(node => node.textContent)).toEqual([`${S.mine}1`, `${S.official}2`]);
  saved.unmount();

  read.mockResolvedValue({ kind: "data", data: [] });
  const empty = render(shell(source)(<ScenarioCatalog />));
  await act(async () => {});
  expect(empty.getByTestId("screen-scenarios").textContent).toBe(S.none);
  expect(empty.queryByRole("searchbox")).toBeNull();
});

test("a failed scenario read says so on both screens and never looks empty", async () => {
  const source = new SyntheticSource();
  vi.spyOn(source, "readScenarios").mockResolvedValue({ kind: "failed" });
  vi.spyOn(source, "readScenario").mockResolvedValue({ kind: "failed" });
  const screen = render(shell(source)(<><ScenarioCatalog /><ScenarioDetail id="id" /></>));
  await act(async () => {});
  expect(screen.getByTestId("screen-scenarios").textContent).toBe(W.readFailed(S.title));
  expect(screen.getByTestId("screen-scenario").textContent).toBe(W.readFailed(S.title) + S.start);
  expect(screen.getAllByRole("alert")).toHaveLength(2);
  expect(screen.container.querySelector(".scenario-empty")).toBeNull();
});

test.each(["missing", "retired"] as const)("a %s scenario shows the empty card, not a failed read", async kind => {
  const source = new SyntheticSource();
  vi.spyOn(source, "readScenario").mockResolvedValue({ kind });
  const screen = render(shell(source)(<ScenarioDetail id="id" />));
  await act(async () => {});
  expect(screen.container.querySelector(".scenario-empty")?.textContent).toBe(W.empty);
  expect(screen.queryByRole("alert")).toBeNull();
  expect(screen.getByRole("button", { name: S.start }).hasAttribute("disabled")).toBe(true);
});

test("a scenario's page says it is loading until its read answers", async () => {
  const screen = render(shell(new SyntheticSource())(<ScenarioDetail id="id" />));
  expect(screen.getByRole("status").textContent).toBe(W.loading);
  expect(screen.queryByText(W.empty)).toBeNull();
  await act(async () => {});
  expect(screen.queryByText(W.loading)).toBeNull();
  expect(screen.getByText(W.empty)).toBeTruthy();
});

test("scenario links open the catalog from the profile and conversation", () => {
  const screen = render(shell(new SyntheticSource())(<><ul><ScenarioRow /></ul><ScenarioEntry agent="a/b" /></>));
  expect(screen.getAllByRole("link", { name: S.title }).map(link => link.getAttribute("href")))
    .toEqual(["#/scenarios", "#/scenarios?agent=a%2Fb"]);
});
