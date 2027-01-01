import { expect, test, type Page } from "@playwright/test";
import { agentTalkPath, conversationItems, routePath, sentMessageId, talkPath, talkText, titlePath, type AgentTalkHistory, type Automation, type GoalItem, type RouteName, type TaskItem, type TalkRequest } from "../../client/src/api/client";
import { SyntheticSource } from "../src/data/synthetic-source";
import { APP, eventSocket, findClippedText, LIST_ROUTES, phoneViewport, serveCore, settledAnimations } from "./helpers";
import { longTalk } from "./long-talk";

test.use({ serviceWorkers: "block" });

const list = (page: Page) => page.getByTestId("goal-list");
const openList = async (page: Page) => {
  if (phoneViewport(page) && await page.getByTestId("chat-back").count()) await page.getByTestId("chat-back").click();
  await expect(list(page)).toBeVisible();
};
const goal = (page: Page, id: string) => list(page).locator(`[data-goal="${id}"] a`);
const related = async (page: Page, id: string) => {
  const row = list(page).locator(`[data-goal="${id}"]`);
  await goal(page, id).hover();
  if (phoneViewport(page)) {
    await page.mouse.down();
    await expect(list(page).locator(".goal-solo[data-preview]")).toBeVisible();
    await page.mouse.up();
  }
  return row.getByRole("button");
};
/** A wide window keeps the ways out of a goal thread in its header's menu; a phone shows them in the header. */
const openThreadMenu = async (page: Page) => { if (!phoneViewport(page)) await page.getByRole("button", { name: "목표 메뉴" }).click(); };
/** Leaves G1's open conversation for another screen: a linked goal beside it, or on a phone, which shows no rows there, the goal's detail. */
const leaveTalk = async (page: Page) => {
  if (phoneViewport(page)) { await page.getByTestId("thread-detail").click(); await expect(page.getByTestId("screen-goal")).toBeVisible(); return; }
  await page.getByTestId("thread-linked").first().dispatchEvent("click");
  await expect(page.locator('[data-testid="goal-thread"][aria-label^="온보딩 문서 갱신"]')).toBeVisible();
};
const backToList = async (page: Page) => {
  if (phoneViewport(page)) await page.getByTestId("back").click();
  await expect(list(page)).toBeVisible();
};

test("a stopped goal keeps its count but not its old activity or place in the composer", async ({ page }) => {
  await serveCore(page, { prepare: ({ scene }) => {
    const stopped = scene.rows.find(row => row.id === "G1");
    if (stopped?.kind !== "goal") throw new Error("missing goal");
    stopped.state = "stopped";
    Object.assign(stopped.goal, { tasks_verified: 0, tasks_planned: 1 });
    scene.rows.find(row => row.id === "G4")!.state = "running";
  } });
  await page.goto("/app/#/talk/ag-1");
  const talk = page.getByTestId("agent-talk");
  await expect.soft(talk.getByTestId("doing-line")).toHaveText("온보딩 문서 갱신");
  await talk.getByTestId("choose-goal").click();
  await expect.soft(talk.getByTestId("goal-options").getByRole("button")).toHaveText(["온보딩 문서 갱신"]);
  await page.goto("/app/#/talk/ag-1/activity");
  const activity = page.getByTestId("side-goal").filter({ hasText: "릴리스 노트 정리" });
  await expect(activity).toContainText("중단됨");
  await expect.soft(activity).not.toContainText("모으는 중");
  if (!phoneViewport(page)) {
    await page.goto("/app/#/todos");
    const row = page.getByTestId("goal-row").filter({ hasText: "릴리스 노트 정리" });
    await expect(row.locator(".goal-status")).toHaveText("중단됨");
    await expect(row.getByRole("img", { name: "0%" })).toBeVisible();
  }
});

test("when the last task stops, the agent has no current goal and its history stays reachable", async ({ page }) => {
  await serveCore(page, { prepare: ({ scene }) => {
    scene.rows.find(row => row.id === "k-101")!.state = "stopped";
    scene.rows.find(row => row.id === "T2")!.state = "done";
  } });
  await page.goto("/app/#/talk/ag-1");
  const talk = page.getByTestId("agent-talk");
  await expect(talk.getByRole("textbox")).toBeVisible();
  await expect.soft(talk.getByTestId("doing-line")).toHaveCount(0);
  await expect.soft(talk.getByTestId("choose-goal")).toHaveCount(0);
  await openList(page);
  const group = page.getByTestId("goal-talk-0");
  await expect.soft(group.getByTestId("talk-running")).toHaveCount(0);
  await expect(goal(page, "G1")).toContainText("중단됨");
  if (!phoneViewport(page)) {
    await goal(page, "G1").click({ button: "right" });
    const menu = page.getByRole("menu", { name: "릴리스 노트 정리" });
    await expect(menu).toBeVisible();
    await expect(menu.getByRole("menuitem", { name: "대화에 인용" })).toHaveCount(0);
  }
});

test("a goal correction has its own receipt and checked file in ordinary chat", async ({page}) => {
  const messages: AgentTalkHistory["messages"] = [], posts: {path: string; body: TalkRequest}[] = [];
  const goalPath = talkPath("G1"), chatPath = agentTalkPath("ag-1");
  await serveCore(page, {
    routes: [...LIST_ROUTES, ["item", "G1"]],
    onApi: async (route,url) => {
      if (url.pathname !== goalPath && url.pathname !== chatPath) return false;
      if (route.request().method() === "POST") {
        const body = route.request().postDataJSON() as TalkRequest;
        posts.push({path:url.pathname,body});
        if (posts.length === 1) await route.abort();
        else {
          if (url.pathname === goalPath) messages.push({role:"user", id:sentMessageId("ag-1",body.id!), text:talkText(body), content:talkText(body), timestamp:Math.floor(Date.now()/1000), ref:{kind:"item",id:"G1"}, to_goal:true,
            outcome:{goal:"G1",delivery:"read",attempts:[{state:"complete"}],saved:{added:[{n:3,title:"검토"}],dropped:[1],decided:1},uncertain:false,results:[]}});
          await route.fulfill({contentType:"text/event-stream",body:"event: done\ndata: {}\n\n"});
        }
      } else await route.fulfill({json:{agent:"ag-1",session_id:"app-ag-1",messages}});
      return true;
    },
  });
  await page.goto("/app/#/talk/ag-1");
  const field = page.getByRole("textbox",{name:"메시지"}), send = page.getByRole("button",{name:"보내기",exact:true});
  const choose = async () => {
    await page.getByTestId("choose-goal").click();
    await page.getByTestId("goal-options").getByText("릴리스 노트 정리",{exact:true}).click();
  };
  await choose();
  await field.fill("검토 표에서 소나무를 빼 주세요");
  await page.getByLabel("목표 지정 해제").click();
  await expect(field).toHaveValue("검토 표에서 소나무를 빼 주세요");
  await choose();
  await send.click();
  await page.getByTestId("talk-resend").click();
  await expect(page.getByTestId("talk-target")).toHaveCount(0);
  await expect(page.getByTestId("talk-delivery")).toHaveText("읽음");
  expect(posts[0].body.id).toBeTruthy();
  expect(posts[1].body.id).toBe(posts[0].body.id);
  await field.fill("오늘 일정은?");
  await send.click();
  await expect.poll(() => posts.map(p => p.path)).toEqual([goalPath,goalPath,chatPath]);
  const saved = messages[0].outcome!;
  messages[0] = {...messages[0],outcome:{...saved,delivery:"applied", proof_ref:{run:"r1",file:"review.json",sha256:"a".repeat(64)}}};
  await page.reload();
  const proof = page.getByTestId("talk-delivery");
  await expect(proof).toContainText("반영됨");
  await expect(proof).toContainText("review.json");
  await proof.click();
  await expect(page).toHaveURL(/runs\/r1\/review.json$/);
  await page.goto(APP + "&cards=demo#/talk/ag-1");
  const question = page.locator('[data-testid="item-card"][data-item="c-ask-1"]');
  await question.getByRole("button",{name:"친구까지",exact:true}).click();
  await expect(question.locator(".item-card-title")).toHaveText("가족 앨범을 누구까지 볼 수 있게 할까요?");
  await expect(question.locator(".item-card-answer")).toHaveText("친구까지");
});

test("Home opens personal tasks in the body or as the phone's own tab, including legacy addresses", async ({ page }) => {
  await page.goto(`${APP}&todos=prepared#/talk`);
  const row = page.getByTestId("home-todos"), tasks = page.getByTestId("screen-todos");
  await expect(row).toHaveAccessibleName(/^내 할 일 \d+$/);
  if (phoneViewport(page)) await expect(page.getByTestId("nav-todos")).toHaveAccessibleName("할 일 " + await row.locator("small").innerText());
  await expect(list(page).getByRole("radiogroup")).toHaveCount(0);
  await expect(list(page).getByText("전체", { exact: true })).toHaveCount(0);
  await expect(list(page).locator(".goal-filters + .home-todos + .goals-body")).toHaveCount(1);
  await row.click();
  await expect(tasks).toBeVisible();
  const grouping = tasks.getByRole("radiogroup");
  await expect(grouping).toHaveCount(1);
  await expect(grouping).toHaveAccessibleName("묶기");
  await expect(grouping.getByRole("radio")).toHaveText(["날짜", "목표"]);
  await expect(tasks.getByText("전체", { exact: true })).toHaveCount(0);
  await expect(page).toHaveURL(/#\/todos$/);
  expect(await page.evaluate(() => history.state.i)).toBe(1);
  if (phoneViewport(page)) {
    await expect(list(page)).toHaveCount(0);
    await expect(page.getByTestId("back")).toHaveCount(0);
    await expect(page.getByTestId("nav-todos")).toHaveAttribute("aria-current", "page");
    await page.goBack();
    await expect(row).toBeVisible();
    await expect(page).toHaveURL(/#\/talk$/);
  } else {
    await expect(row).toHaveAttribute("aria-current", "page");
    await expect(page.locator(".content").getByTestId("screen-todos")).toBeVisible();
    await expect(page.getByTestId("agent-talk")).toHaveCount(0);
  }
  for (const address of ["talk?view=mine", "todos"]) {
    await page.goto(`${APP}&todos=prepared&direct=${address.length}#/${address}`);
    await expect(page).toHaveURL(/#\/todos$/);
    await expect(tasks.getByTestId("todo-quick-add")).toBeVisible();
    if (phoneViewport(page)) {
      await page.getByTestId("nav-home").click();
      await expect(row).toBeVisible();
    } else await expect(row).toHaveAttribute("aria-current", "page");
  }
});

test("Feed draws only the selected radio's accent underline without pushing history", async ({ page }) => {
    await page.goto(`${APP}#/feed?view=timeline`);
    const tabs = page.getByRole("radiogroup", { name: "피드 보기", exact: true });
    const radios = tabs.getByRole("radio");
    await expect(radios).toHaveCount(2);
    await expect(radios.first()).toHaveText("타임라인");
    await expect(radios.last()).toHaveText("아티클");
    const depth = await page.evaluate(() => history.length);
    for (const active of [0, 1, 0]) {
      if (active !== 0 || await radios.last().isChecked()) await radios.nth(active).click();
      await expect(radios.nth(active)).toBeChecked();
      const marks = await radios.evaluateAll(buttons => buttons.map(button => {
        const style = getComputedStyle(button), line = getComputedStyle(button, "::after");
        const probe = document.createElement("span");
        probe.style.color = "var(--accent)";
        button.appendChild(probe);
        const accent = getComputedStyle(probe).color;
        probe.remove();
        return { background: style.backgroundColor, radius: style.borderRadius,
          mark: line.content === "none" ? null : [line.backgroundColor === accent, line.height, line.bottom, line.left, line.right] };
      }));
      const inset = phoneViewport(page) ? "8px" : "6px";
      expect(marks).toEqual([0, 1].map(i => ({ background: "rgba(0, 0, 0, 0)", radius: "0px",
        mark: active === i ? [true, "2px", "0px", inset, inset] : null })));
      expect(await page.evaluate(() => history.length)).toBe(depth);
    }
});

test("the face row sits above personal tasks and every group offers chat, status and a message preview when available", async ({ page }) => {
  const phone = phoneViewport(page);
  await page.goto(`${APP}&chats=demo#/talk`);
  await openList(page);
  const filters = list(page).locator(".goal-filters button");
  await expect(filters).toHaveCount(4);
  expect(await filters.evaluateAll(buttons => buttons.map(b => b.getAttribute("aria-label")))).toEqual(["전체 에이전트", "Pesk 목표만 보기", "Mirel 목표만 보기", "Quenna 목표만 보기"]);
  await expect(filters.first()).toHaveAttribute("aria-pressed", "true");
  expect((await filters.first().boundingBox())!.x).toBe((await list(page).boundingBox())!.x + (phone ? 16 : 20));
  const tasks = (await list(page).getByTestId("home-todos").boundingBox())!;
  for (const button of await filters.all()) {
    const box = (await button.boundingBox())!;
    expect(box.y + box.height).toBeLessThanOrEqual(tasks.y);
    if (phone) expect(Math.min(box.width, box.height)).toBeGreaterThanOrEqual(44);
  }
  await expect(list(page).locator(".goal-agent-name")).toHaveText(["Pesk", "Quenna", "Mirel"]);
  const first = list(page).getByTestId("goal-talk-0");
  await expect(first.locator(".goal-agent-state")).toHaveText("진행 중");
  await expect(first.getByTestId("talk-running")).toBeVisible();
  await expect(first.getByTestId("talk-wait")).toHaveCount(0);
  await expect(first.getByTestId("talk-preview")).toHaveText("변경 목록을 모으는 중이에요. 배포 순서는 답을 기다려요.");
  await expect(first.getByTestId("talk-preview")).toHaveAttribute("title", "변경 목록을 모으는 중이에요. 배포 순서는 답을 기다려요.");
  await expect(first.getByRole("link", { name: "Pesk 대화" })).toHaveAttribute("href", "#/talk/ag-1");
  if (!phone) {
    await expect(page.getByLabel("메뉴 접기")).toHaveCount(0);
    await page.reload();
    await expect(first).toBeVisible();
  }
});

test("on a phone a goal's text keeps clear of its related-work button while that is pressed", async ({ page }) => {
  test.skip(!phoneViewport(page), "phone layout only");
  await page.goto(`${APP}#/talk/ag-1`);
  await openList(page);
  const button = await related(page, "G1");
  await button.focus();
  await button.hover();
  // WebKit takes the focus off a pressed button, so the press alone has to keep the room.
  await page.mouse.down();
  await expect(button).toHaveCSS("opacity", "1");
  const room = await button.evaluate((el) => {
    const link = el.parentElement!.querySelector("a")!;
    return el.getBoundingClientRect().left - (link.getBoundingClientRect().right - parseFloat(getComputedStyle(link).paddingRight));
  });
  expect(room).toBeGreaterThanOrEqual(0);
});

test("on a phone the revealed related-work button stays clickable even if focus is dropped", async ({ page }) => {
  test.skip(!phoneViewport(page), "phone layout only");
  await page.goto(`${APP}#/talk/ag-1`);
  await openList(page);
  const button = await related(page, "G1");
  // On macOS WebKit and iOS Safari (which skips :active on touch without touchstart), dropping focus must not hide the button before click.
  await button.evaluate((el: HTMLElement) => el.blur());
  await expect(button).toHaveCSS("pointer-events", "auto");
  await expect(button).toHaveCSS("opacity", "1");
  await button.click();
  await expect(page.getByTestId("goal-related")).toContainText("릴리스 노트 정리");
});

test("goal filter, independent menu, solo, private drafts and return", async ({ page }) => {
  await page.goto(`${APP}#/talk/ag-1`);
  const field = page.locator(".agent-talk-form textarea");
  await field.fill("ordinary");
  await openList(page);
  if (!phoneViewport(page)) {
    await expect(page.getByLabel(/^(목표 고정|고정 해제|목표 닫기|목표 열기)$/)).toHaveCount(0);
    await list(page).getByRole("link", { name: "Mirel 대화" }).click();
    await expect(page.getByTestId("agent-talk-name")).toHaveText("Mirel");
    await expect(list(page)).toBeVisible();
    await expect(page.getByTestId("rail")).toBeVisible();
  }
  await list(page).getByTestId("home-todos").click();
  await expect(page.getByTestId("todo-quick-add")).toBeVisible();
  if (phoneViewport(page)) {
    await expect(goal(page, "G12")).toHaveCount(0);
    await page.getByTestId("nav-home").click();
  }
  await expect(goal(page, "G12")).toBeVisible();
  await list(page).getByLabel("Pesk 접기").click();
  await expect(goal(page, "G1")).toHaveCount(0);
  await list(page).getByLabel("Pesk 펼치기").click();
  await list(page).getByLabel("Pesk 목표만 보기").click();
  await expect(goal(page, "G2")).toHaveCount(0);
  await expect(list(page).getByLabel("Pesk 필터 해제")).toHaveAttribute("aria-pressed", "true");
  await expect(list(page).getByText("모든 에이전트")).toHaveCount(0);
  const open = await related(page, "G1");
  await expect(open).toHaveAccessibleName("릴리스 노트 정리 · 관련 작업 보기");
  await open.click();
  if (phoneViewport(page)) {
    await expect(page.getByTestId("goal-related")).toContainText("릴리스 노트 정리");
    await page.getByTestId("page-back").click();
    await expect(list(page).getByLabel("Pesk 필터 해제")).toHaveAttribute("aria-pressed", "true");
  } else {
    await expect(open).toHaveAccessibleName("릴리스 노트 정리 · 관련 작업 닫기");
    await expect(list(page).getByTestId("goal-solo")).toContainText("릴리스 노트 정리");
  }
  await goal(page, "G1").click();
  const thread = page.getByTestId("goal-thread");
  await expect(thread).toContainText("깨지는 변경은 맨 위에 올려 주세요.");
  if (phoneViewport(page)) await expect(list(page)).toHaveCount(0);
  await expect(field).toHaveValue("");
  await field.fill("release draft");
  await backToList(page);
  await expect(goal(page, "G2")).toHaveCount(0);
  await list(page).getByLabel("전체 에이전트").click();
  await goal(page, "G2").click();
  await expect(field).toHaveValue("");
  await field.fill("other draft");
  await backToList(page);
  await goal(page, "G1").click();
  await expect(field).toHaveValue("release draft");
  await openThreadMenu(page);
  const ordinary = page.getByRole("link", { name: "Pesk 일반 대화" });
  await expect(ordinary.locator(".mark")).toBeVisible();
  await ordinary.click();
  await expect(field).toHaveValue("ordinary");
});

test("a goal thread's header names who talks, the goal's state and its start under its title, renames the goal in place and leads to its detail; what the goal is doing stands over its folded conversation", async ({ page }) => {
  const phone = phoneViewport(page);
  await page.goto(`${APP}#/threads/ag-1/G1`);
  const thread = page.getByTestId("goal-thread"), head = page.locator(".thread-head");
  await expect(thread.getByTestId("goal-page")).toBeVisible();
  // Under the title stand the goal's state and start, after its agent's face on a wide window.
  const title = head.getByRole("button", { name: "릴리스 노트 정리 이름 바꾸기" });
  await expect(head.locator("small .one-line")).toHaveText("진행 중 · 2일 전 시작");
  await expect(head.locator("small .mark")).toHaveCount(phone ? 0 : 1);
  if (!phone) {
    const [name, rename, more] = await Promise.all([title, head.getByTestId("thread-rename"), head.getByTestId("thread-menu")].map(async (el) => (await el.boundingBox())!));
    expect(name.x + name.width).toBeLessThanOrEqual(rename.x);
    expect(rename.x + rename.width).toBeLessThanOrEqual(more.x);
  }
  expect(await head.evaluate((el) => { const [t, s] = [el.querySelector("h1")!.getBoundingClientRect(), el.querySelector("small")!.getBoundingClientRect()]; return s.top >= t.bottom - 1 && Math.abs(s.left - t.left) < 1; })).toBe(true);
  // A wide window keeps the two ways out in a menu, which Escape closes and gives the focus back.
  const ordinary = head.getByRole("link", { name: "Pesk 일반 대화" }), menu = head.getByRole("button", { name: "목표 메뉴" });
  await openThreadMenu(page);
  await expect(ordinary).toHaveAttribute("href", "#/talk/ag-1");
  if (!phone) {
    await ordinary.focus();
    await page.keyboard.press("Escape");
    await expect(ordinary).toHaveCount(0);
    await expect(menu).toBeFocused();
    // Tabbing out of it closes it too.
    await menu.click();
    await ordinary.focus();
    await page.keyboard.press("Tab");
    await expect(menu).toHaveAttribute("aria-expanded", "false");
  }
  // What the goal is doing fills the page, over the folded conversation and the composer, which names where the message goes.
  const context = thread.locator(".thread-context");
  await expect(context).toContainText("릴리스마다 바뀐 점을 한곳에 모으는 중");
  expect(await thread.evaluate((el) => { const [ctx, bar, form] = [".thread-rows", ".goal-talk-bar", ".agent-talk-form"].map((each) => el.querySelector(each)!.getBoundingClientRect()); return ctx.bottom <= bar.top && bar.bottom <= form.top; })).toBe(true);
  await expect(thread.getByTestId("talk-target")).toHaveText("보낼 곳릴리스 노트 정리");
  await expect(thread.getByRole("textbox", { name: "메시지" })).toHaveAttribute("placeholder", "릴리스 노트 정리에 메시지");
  // A press on the title gives the name field with 저장 and 취소; Escape and 취소 leave the name as it was.
  await title.click();
  const name = page.getByRole("textbox", { name: "목표 이름" }), form = page.getByTestId("goal-rename");
  await expect(name).toBeFocused();
  await expect(name).toHaveValue("릴리스 노트 정리");
  expect(await form.getByRole("button").evaluateAll((all) => all.map((each) => each.getAttribute("aria-label")))).toEqual(["저장", "취소"]);
  await name.fill("  ");
  await expect(form.getByRole("button", { name: "저장" })).toBeDisabled();
  await name.press("Escape");
  await expect(title).toBeVisible();
  await expect(phone ? title : head.getByTestId("thread-rename")).toBeFocused();
  await title.click();
  await name.fill("바뀌지 않을 이름");
  await form.getByRole("button", { name: "취소" }).click();
  await expect(title).toBeVisible();
  // 저장 renames the goal: the header, and on a wide window the goal's row beside it, carry the new name.
  await (phone ? title : head.getByRole("button", { name: "목표 이름 바꾸기", exact: true })).click();
  await name.fill("릴리스 노트 다듬기");
  await form.getByRole("button", { name: "저장" }).click();
  await expect(head.getByRole("button", { name: "릴리스 노트 다듬기 이름 바꾸기" })).toBeVisible();
  await expect(name).toHaveCount(0);
  if (!phone) await expect(goal(page, "G1")).toContainText("릴리스 노트 다듬기");
  // The way to progress and results opens the goal's detail, and going back returns to the thread.
  await openThreadMenu(page);
  await head.getByRole("link", { name: "진행 상황과 결과물" }).click();
  await expect(page).toHaveURL(/#\/goals\/G1$/);
  await expect(page.getByTestId("screen-goal")).toBeVisible();
  // The header stays beside the detail on a wide window, with its menu closed by the press on the link.
  if (!phone) await expect(menu).toHaveAttribute("aria-expanded", "false");
  await page.goBack();
  await expect(thread.getByTestId("goal-page")).toBeVisible();
  await expect(ordinary).toHaveCount(phone ? 1 : 0);
});

const NEXT = "항목별 설명 쓰기", LAST = "깨지는 변경 확인", UNREADABLE = "unreadable";
const rowOf = <K extends "goal" | "task">(source: SyntheticSource, kind: K, id: string) => {
  const row = source.scene.rows.find((each) => each.id === id && each.kind === kind);
  if (!row) throw new Error(`no ${kind} ${id}`);
  return row as K extends "goal" ? GoalItem : TaskItem;
};
/** G1 with three steps, one of them proved, between an earlier and a later goal and one the core does not give. */
async function servePlannedGoal(page: Page, messages: AgentTalkHistory["messages"] = [{ role: "assistant", content: "변경 목록은 모았어요.", id: "a", timestamp: 1 }]) {
  const routes: readonly (readonly [RouteName, string?])[] = [...LIST_ROUTES, ["item", "G1"], ["item", "G4"], ["item", "G5"], ["items", conversationItems("conv-G1")]];
  const checks: { status: number; automations: Automation[]; held?: Promise<void> } = { status: 200, automations: [] };
  const { socket, onSocket } = eventSocket();
  let scene!: SyntheticSource, served!: Map<string, unknown>;
  await serveCore(page, {
    routes,
    prepare: (source) => {
      Object.assign(rowOf(source, "goal", "G1").goal, { tasks_verified: 1, tasks_planned: 3, follows: "G4", followed_by: ["G5", UNREADABLE] });
      const first = rowOf(source, "task", "k-101"), runs = [{ ...first.task.runs[0], state: "proven" as const }];
      Object.assign(first, { state: "done", task: { ...first.task, runs } });
      source.scene.rows.push(
        { ...first, id: "k-201", title: NEXT, state: "running", task: { ...first.task, n: 2, after: [1], runs: [{ ...runs[0], run: "r-201", state: "checking" }] } },
        { ...first, id: "k-202", title: LAST, state: "not_started", task: { ...first.task, n: 3, after: [2], runs: [] } },
      );
    },
    mutate: (source, bodies) => { scene = source; served = bodies; },
    onSocket,
    onApi: async (route, url) => {
      if (url.pathname === routePath("automations", "ag-1")) {
        await checks.held;
        await route.fulfill({ status: checks.status, json: { automations: checks.automations } });
        return true;
      }
      const id = ["G1", "G4", "G5"].find((each) => url.pathname === talkPath(each));
      if (!id) return false;
      await route.fulfill({ json: { agent: id === "G5" ? "ag-2" : "ag-1", session_id: `conv-${id}`, messages } });
      return true;
    },
  });
  /** Changes the scene, serves it from then on and tells the open page through the event stream alone. */
  const change = async (edit: (source: SyntheticSource) => void, event: object) => {
    const opened = await socket();
    edit(scene);
    // A source answers `unchanged` for rows edited in place, so one that has served nothing reads them.
    const source = new SyntheticSource({ scene: scene.scene });
    for (const [name, id] of routes) {
      const result = await source.read(name, id);
      if (result.kind === "data") served.set(routePath(name, id), result.data);
    }
    opened.send(JSON.stringify({ cursor: "c2", events: [event] }));
  };
  return { change, checks, socket };
}

test("a goal's progress and its linked goals are rows of one card that follow the event stream, and an unreadable goal leaves no trace", async ({ page }) => {
  const { change } = await servePlannedGoal(page);
  const refused = page.waitForResponse((response) => new URL(response.url()).pathname === routePath("item", UNREADABLE));
  await page.goto("/app/#/threads/ag-1/G1");
  expect((await refused).status()).toBe(404);
  const card = page.locator(".thread-context > ul").first(), progress = page.getByTestId("thread-progress"), linked = page.getByTestId("thread-linked");
  await expect(progress.locator("strong")).toHaveText("진행 1/3");
  await expect(progress.getByRole("img")).toHaveAccessibleName("33%");
  await expect(progress.locator("small")).toHaveText(`${NEXT} · 검증 중`);
  await expect(progress).toHaveAttribute("href", "#/goals/G1");
  await expect(linked.locator("strong")).toHaveText(["온보딩 문서 갱신", "검색 속도 개선"]);
  await expect(linked.locator("small")).toHaveText([/^이전 목표/, /^후속 목표/]);
  // The progress, the steps, the one open question and the two readable goals fill the card: no row, count or gap stands for the third.
  const shape = await card.evaluate((el) => {
    const rows = [...el.children].map((row) => row.getBoundingClientRect()), box = el.getBoundingClientRect(), style = getComputedStyle(el);
    return { rows: rows.length, gaps: rows.slice(1).map((row, i) => Math.round(row.top - rows[i].bottom)), end: Math.round(box.bottom - rows.at(-1)!.bottom - parseFloat(style.paddingBottom) - parseFloat(style.borderBottomWidth)),
      rules: [...el.children].map((row) => getComputedStyle(row).borderTopWidth), chevrons: el.querySelectorAll("li > a > .icon:last-child").length };
  });
  expect(shape).toEqual({ rows: 5, gaps: [0, 0, 0, 0], end: 0, rules: ["0px", "1px", "1px", "1px", "1px"], chevrons: 4 });
  await expect(page.getByTestId("goal-thread")).not.toContainText(UNREADABLE);

  await page.evaluate(() => { document.documentElement.dataset.opened = "once"; });
  await change((source) => {
    rowOf(source, "goal", "G1").goal.tasks_verified = 2;
    rowOf(source, "task", "k-201").state = "done";
    rowOf(source, "goal", "G5").title = "검색 색인 바꾸기";
  }, { source: "goals", kind: "task", id: "G5" });
  await expect(linked.locator("strong").last()).toHaveText("검색 색인 바꾸기");
  await change(() => {}, { source: "goals", kind: "task", id: "G1" });
  await expect(progress.locator("strong")).toHaveText("진행 2/3");
  await expect(progress.getByRole("img")).toHaveAccessibleName("67%");
  await expect(progress.locator("small")).toHaveText(`${LAST} · 예정`);
  await expect(page.locator("html")).toHaveAttribute("data-opened", "once");
});

test("a goal's own follow-ups tell a delay from an outcome out of reach, follow the event stream and never pass off an unread list as none", async ({ page }) => {
  const { change, checks } = await servePlannedGoal(page);
  const followUp = (id: string, name: string, more: Partial<Automation>): Automation =>
    ({ id, name, kind: "follow_up", target_kind: "goal", target_id: "G1", state: "waiting", when: "", revision: 1, fires: [], next_run: Math.floor(Date.parse("2027-01-05T09:00:00+09:00") / 1000), ...more });
  const delayed = followUp("f1", "인쇄소 견적", { external_wait_reason: "인쇄소 답이 늦어짐" });
  const own = [followUp("f4", "단계의 확인", { target_kind: "task", target_id: "k-201", external_wait_reason: "검토자 답을 기다림" }), followUp("f5", "질문의 확인", { target_kind: "todo", target_id: "T2" })];
  checks.automations = [delayed, ...own, followUp("f6", "다른 할 일의 확인", { target_kind: "todo", target_id: "T3" }), followUp("f2", "다른 목표의 확인", { target_id: "G4" }), followUp("f3", "끝난 확인", { state: "fired", next_run: null })];
  let give = () => {};
  checks.held = new Promise<void>((resolve) => (give = resolve));
  await page.goto("/app/#/threads/ag-1/G1");
  const unread = page.getByTestId("thread-checks-unread"), rows = page.getByTestId("thread-check"), routine = { source: "goals", kind: "routine", id: "f1" };
  // While the list is being read no row stands for it, so a goal without follow-ups does not move.
  await expect(page.getByTestId("thread-linked")).toHaveCount(2);
  await expect(unread).toHaveCount(0);
  await expect(page.locator(".thread-context")).not.toContainText("불러오는 중");
  give();
  // The goal's own follow-ups and those of its steps and to-dos.
  await expect(rows.locator("strong")).toHaveText(["인쇄소 견적", "단계의 확인", "질문의 확인"]);
  await expect(unread).toHaveCount(0);
  await expect(rows.locator("small").first()).toHaveText(/^인쇄소 답이 늦어짐 · 다음 실행 1월 5일 \d\d:00$/);
  await expect(rows.locator("small").nth(1)).toHaveText(/^검토자 답을 기다림 · 다음 실행 1월 5일 \d\d:00$/);
  await expect(page.locator(".thread-context")).not.toContainText(/다른 목표의 확인|다른 할 일의 확인/);

  checks.automations = [followUp("f1", "인쇄소 견적", { state: "ended", next_run: null, end_reason: "unattainable", end_evidence: "인쇄소가 주문을 취소함", end_alternatives: ["전자 문서로 배포"] })];
  await change(() => {}, routine);
  await expect(rows.locator("small")).toHaveText(["달성 불가 · 인쇄소가 주문을 취소함 · 대안: 전자 문서로 배포"]);

  checks.status = 500;
  await change(() => {}, routine);
  await expect(unread).toContainText("읽기 실패");
  await expect(rows).toHaveCount(1);
  Object.assign(checks, { status: 200, automations: [delayed] });
  await unread.getByRole("button", { name: "다시 시도" }).click();
  await expect(unread).toHaveCount(0);
  await expect(rows.locator("small")).toContainText("인쇄소 답이 늦어짐");

  // A goal that ended still says why an outcome was out of reach, and waits for nothing.
  checks.automations = [delayed, followUp("f7", "인쇄 주문", { state: "ended", next_run: null, end_reason: "unattainable", end_evidence: "인쇄소가 주문을 취소함" })];
  await change((source) => { rowOf(source, "goal", "G1").state = "done"; }, { source: "goals", kind: "task", id: "G1" });
  await change(() => {}, routine);
  await expect(rows).toHaveText(["인쇄 주문달성 불가 · 인쇄소가 주문을 취소함"]);
});

for (const [kind, address] of [["an agent's chat", "#/talk/ag-1"], ["a goal thread", "#/threads/ag-1/G1/talk"]] as const) test(`${kind} read just above its end follows replies again once a taller window reaches the end`, async ({ page }) => {
  const now = Math.floor(Date.now() / 1000), messages: AgentTalkHistory["messages"] = longTalk("ag-1", now).messages.map((message, i) => ({ ...message, id: `m${i}` }));
  const { socket, onSocket } = eventSocket();
  await serveCore(page, {
    routes: [...LIST_ROUTES, ["item", "G1"], ["items", conversationItems("conv-G1")]],
    onSocket,
    onApi: async (route, url) => {
      if (url.pathname !== talkPath("G1") && url.pathname !== agentTalkPath("ag-1")) return false;
      await route.fulfill({ json: { agent: "ag-1", session_id: url.pathname === talkPath("G1") ? "conv-G1" : "app-ag-1", messages } });
      return true;
    },
  });
  await page.goto(`/app/${address}`);
  const scroller = page.locator(phoneViewport(page) ? ".phone-main" : ".agent-talk-turns"), jump = page.getByTestId("talk-jump");
  await expect.poll(() => scroller.evaluate((el) => el.scrollTop)).toBeGreaterThan(2000);
  await scroller.evaluate((el) => { el.scrollTop = el.scrollHeight - el.clientHeight - 100; });
  await expect(jump).toBeVisible();
  const size = page.viewportSize()!;
  await page.setViewportSize({ ...size, height: size.height + 200 });
  await expect(jump).toHaveCount(0);
  const opened = await socket();
  messages.push({ role: "assistant", content: "마지막 확인도 끝났어요.\n\n- 목록\n- 검토\n- 결과", id: "later", timestamp: now });
  opened.send(JSON.stringify({ cursor: "c2", events: [{ source: "talk", kind: "message", id: "ag-1", at: now }] }));
  await expect(page.getByTestId("talk-reply").last()).toContainText("마지막 확인도 끝났어요.");
  await expect.poll(() => scroller.evaluate((el) => el.scrollHeight - el.scrollTop - el.clientHeight)).toBeLessThanOrEqual(1);
  await expect(jump).toHaveCount(0);
});

test("Back from a goal opened in the page's rows returns to the same page and reading position", async ({ page }) => {
  await servePlannedGoal(page);
  // Low enough that the page scrolls with the rows still in view.
  await page.setViewportSize({ ...page.viewportSize()!, height: 560 });
  await page.goto("/app/#/threads/ag-1/G1");
  const scroller = page.locator(phoneViewport(page) ? ".phone-main" : ".goal-page"), top = () => scroller.evaluate((el) => el.scrollTop);
  await expect(page.getByTestId("thread-linked")).toHaveCount(2);
  await expect(page.getByTestId("goal-checks")).toBeVisible();
  const opened = { "thread-progress": page.getByTestId("screen-goal"), "thread-linked": page.locator('[data-testid="goal-thread"][aria-label^="온보딩 문서 갱신"]') };
  for (const [row, address, position] of [["thread-progress", /#\/goals\/G1$/, 90], ["thread-linked", /#\/threads\/ag-1\/G4$/, 120]] as const) {
    // Follow the row before the browser delivers the scroll event. Each visit leaves a different position.
    const leftAt = await scroller.evaluate((el, { row, position }) => {
      el.scrollTop = position;
      const read = el.scrollTop;
      el.querySelector<HTMLElement>(`[data-testid="${row}"]`)!.click();
      return read;
    }, { row, position });
    expect(leftAt).toBe(position);
    await expect(page).toHaveURL(address);
    await expect(opened[row]).toBeVisible();
    await page.goBack();
    await expect(page).toHaveURL(/#\/threads\/ag-1\/G1$/);
    await expect(page.getByTestId("thread-linked")).toHaveCount(2);
    await expect.poll(top, row).toBe(position);
  }
});

test("a goal's page shows its steps, question, latest output, checks and sources, follows the event stream and folds its conversation beside it", async ({ page }) => {
  const phone = phoneViewport(page);
  const { change } = await servePlannedGoal(page);
  await page.route((url) => url.pathname === routePath("item", "G1") + "/sources", (route) => route.fulfill({ json: { goal: "G1", sources: [{ instruction: "i1", origin: { file: { repo: "inbox", path: "changes.txt" }, version: "abcdef0123", commit: "c1" }, files: [] }] } }));
  const run = (source: SyntheticSource, id: string, state: TaskItem["task"]["runs"][number]["state"], file: string, at: number) => {
    const { task } = rowOf(source, "task", "k-201");
    task.runs = [...task.runs, { ...task.runs[0], run: id, attempt: task.runs.length + 1, state, artifacts: [file], at }];
  };
  await page.goto("/app/#/threads/ag-1/G1");
  const steps = page.getByTestId("goal-steps").getByRole("listitem"), latest = page.getByTestId("goal-latest"), checks = page.getByTestId("goal-checks");
  await expect(steps).toHaveText([/완료$/, new RegExp(`^${NEXT}.*검증 중$`), new RegExp(`^${LAST}.*예정$`)]);
  await expect(page.locator(".thread-rows").getByText("답을 기다리는 질문")).toBeVisible();
  await expect(checks.getByRole("heading")).toHaveText("완료 조건 · 자동 검증 1/3");
  await expect(checks.getByRole("listitem")).toHaveText([/자동 검증$/, /검증 중$/, /예정$/]);
  await expect(page.getByTestId("goal-sources")).toContainText("abcdef01");
  // Each part stands under the one before, and the folded conversation over the field.
  const tops = (ids: string[]) => page.evaluate((all) => all.map((id) => document.querySelector(`[data-testid="${id}"]`)!.getBoundingClientRect().top), ids);
  for (const ids of [["goal-steps", "goal-checks", "goal-sources"], ["goal-talk-open", "talk-target"]]) { const all = await tops(ids); expect(all).toEqual([...all].sort((a, b) => a - b)); }

  // A refused newer draft never takes the one that passed away.
  await page.evaluate(() => { document.documentElement.dataset.opened = "once"; });
  await change((source) => { run(source, "r-old", "accepted", "draft-1.txt", 1_900_000_001); run(source, "r-new", "rejected", "draft-2.txt", 1_900_000_002); }, { source: "goals", kind: "run", id: "r-new" });
  await expect(page.getByTestId("goal-outputs")).toContainText("draft-2.txt");
  await expect(latest).toContainText(`${NEXT} · 검증 실패`);
  await expect(page.getByTestId("goal-usable")).toContainText("draft-1.txt");
  await expect(checks.getByRole("listitem").nth(1)).toHaveText(/검증 실패$/);
  await change((source) => {
    run(source, "r-last", "proven", "draft-3.txt", 1_900_000_003);
    rowOf(source, "task", "k-201").state = "done";
    rowOf(source, "goal", "G1").goal.tasks_verified = 2;
  }, { source: "goals", kind: "run", id: "r-last" });
  await expect(page.getByTestId("goal-outputs")).toContainText("draft-3.txt");
  await expect(page.getByTestId("goal-usable")).toHaveCount(0);
  await expect(checks.getByRole("heading")).toHaveText("완료 조건 · 자동 검증 2/3");
  await expect(steps.nth(1)).toHaveText(/완료$/);
  await expect(page.locator("html")).toHaveAttribute("data-opened", "once");
  expect(await findClippedText(page.getByTestId("goal-page"), ".one-line")).toEqual([]);
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);

  // The conversation opens beside the page on a wide window and over it on a phone; the draft stays in the one field.
  const field = page.getByRole("textbox", { name: "메시지" }), bar = page.getByTestId("goal-talk-open");
  await field.fill("쓰던 글");
  await expect(bar).toContainText("변경 목록은 모았어요.");
  await expect(page.getByTestId("talk-reply")).toHaveCount(0);
  await bar.click();
  await expect(page.getByTestId("talk-reply")).toBeVisible();
  await expect(field).toHaveValue("쓰던 글");
  if (phone) {
    await expect(page.getByTestId("goal-page")).toHaveCount(0);
    await page.getByTestId("back").click();
  } else {
    const [left, right] = await Promise.all([page.getByTestId("goal-page"), page.getByTestId("talk-reply")].map(async (el) => (await el.boundingBox())!));
    expect(left.x + left.width).toBeLessThanOrEqual(right.x);
    await expect(page.getByTestId("goal-talk-fold")).toBeFocused();
    await page.keyboard.press("Enter");
    await expect(bar).toBeFocused();
  }
  await expect(page.getByTestId("goal-page")).toBeVisible();
  await expect(page.getByTestId("talk-reply")).toHaveCount(0);
  await expect(field).toHaveValue("쓰던 글");
});

test("the goal's card in the chat leads to the goal's page, and a pane too narrow for both shows the open conversation alone", async ({ page }) => {
  await page.goto(`${APP}#/talk/ag-1/items/G1`);
  await page.getByRole("link", { name: "목표 열기" }).click();
  await expect(page).toHaveURL(/#\/threads\/ag-1\/G1$/);
  await expect(page.getByTestId("goal-page")).toBeVisible();
  if (phoneViewport(page)) return;
  await page.setViewportSize({ width: 960, height: 800 });
  await page.getByTestId("goal-talk-open").click();
  await expect(page.getByTestId("talk-reply")).toBeVisible();
  await expect(page.getByTestId("goal-page")).toBeHidden();
  await page.getByTestId("goal-talk-fold").click();
  await expect(page.getByTestId("goal-page")).toBeVisible();
});

test("Back from a goal's detail keeps a long reply read in the middle of the thread where it was", async ({ page }) => {
  await servePlannedGoal(page, longTalk("ag-1", Math.floor(Date.now() / 1000)).messages.map((message, i) => ({ ...message, id: `m${i}` })));
  await page.goto("/app/#/threads/ag-1/G1/talk");
  const scroller = page.locator(phoneViewport(page) ? ".phone-main" : ".agent-talk-turns"), detail = page.getByTestId("screen-goal");
  const settled = () => page.evaluate(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))));
  if (!phoneViewport(page)) await expect(page.getByTestId("thread-linked")).toHaveCount(2);
  await expect.poll(() => scroller.evaluate((el) => el.scrollTop)).toBeGreaterThan(2000);
  // Deep inside the reply, which wraps to another height beside the opened detail. This stands apart from the case above:
  // opening another thread first hides the browser's own scroll anchoring, which moved the reply.
  const reply = page.locator('[data-thread-key="m25"]'), offset = () => reply.evaluate((el) => el.getBoundingClientRect().top);
  await scroller.evaluate((el) => { el.scrollTop += el.querySelector('[data-thread-key="m25"]')!.getBoundingClientRect().top - el.getBoundingClientRect().top + 240; });
  await settled();
  const place = await offset();
  await page.getByTestId(phoneViewport(page) ? "thread-detail" : "thread-progress").dispatchEvent("click");
  await expect(detail).toBeVisible();
  await settled();
  await page.goBack();
  // A wide window keeps the thread beside the detail, so only the detail's leaving says the thread has its width back.
  await expect(detail).toHaveCount(0);
  if (!phoneViewport(page)) await expect(page.getByTestId("thread-linked")).toHaveCount(2);
  await settled();
  await expect.poll(async () => Math.abs((await offset()) - place)).toBeLessThanOrEqual(1);
});

test("Back keeps the message being read when the full history puts older ones above this device's copy", async ({ page }) => {
  const now = Math.floor(Date.now() / 1000);
  // The device keeps the newest 200 messages, so the first ones come only with the full history.
  const older = Array.from({ length: 220 }, (_, i) => ({ role: i % 2 ? "assistant" as const : "user" as const, content: `이전 이야기 ${i}`, id: `p${i}`, timestamp: now - 9 * 86_400 + i * 60 }));
  await servePlannedGoal(page, [...older, ...longTalk("ag-1", now).messages.map((message, i) => ({ ...message, id: `m${i}` }))]);
  await page.goto("/app/#/threads/ag-1/G1/talk");
  const scroller = page.locator(phoneViewport(page) ? ".phone-main" : ".agent-talk-turns"), reply = page.locator('[data-thread-key="m25"]');
  const settled = () => page.evaluate(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))));
  await expect(page.locator('[data-thread-key="p0"]')).toHaveCount(1);
  await expect.poll(() => scroller.evaluate((el) => el.scrollTop)).toBeGreaterThan(2000);
  await scroller.evaluate((el) => { el.scrollTop += el.querySelector('[data-thread-key="m25"]')!.getBoundingClientRect().top - el.getBoundingClientRect().top + 240; });
  await settled();
  const offset = () => reply.evaluate((el) => el.getBoundingClientRect().top), place = await offset();
  await leaveTalk(page);
  await page.goBack();
  await expect(page.locator('[data-thread-key="p0"]')).toHaveCount(1);
  await settled();
  await expect.poll(async () => Math.abs((await offset()) - place)).toBeLessThanOrEqual(1);

  // The same holds for somebody who scrolls up in the copy, before the full history is there.
  await page.getByTestId("talk-jump").click();
  await expect(page.getByTestId("talk-jump")).toHaveCount(0);
  await leaveTalk(page);
  let give = () => {};
  const held = new Promise<void>((resolve) => (give = resolve));
  await page.route((url) => url.pathname === talkPath("G1"), async (route) => { await held; await route.fallback(); });
  await page.goBack();
  await expect(page.getByTestId("talk-copy")).toBeVisible();
  await expect(page.locator('[data-thread-key="p0"]')).toHaveCount(0);
  await settled();
  await scroller.evaluate((el) => { el.scrollTop += el.querySelector('[data-thread-key="m25"]')!.getBoundingClientRect().top - el.getBoundingClientRect().top + 240; });
  await expect(page.getByTestId("talk-jump")).toBeVisible();
  await settled();
  const read = await offset();
  give();
  await expect(page.locator('[data-thread-key="p0"]')).toHaveCount(1);
  await settled();
  await expect.poll(async () => Math.abs((await offset()) - read)).toBeLessThanOrEqual(1);
});

test("a reply that arrives while a scroll down is not told yet leaves the window where the owner moved it", async ({ page }) => {
  const now = Math.floor(Date.now() / 1000), messages: AgentTalkHistory["messages"] = longTalk("ag-1", now).messages.map((message, i) => ({ ...message, id: `m${i}` }));
  // Holds the browser's scroll events back from the app, as when a reply is drawn before the event of the same frame.
  await page.addInitScript(() => window.addEventListener("scroll", (event) => { if ((window as unknown as { holdScroll?: boolean }).holdScroll) event.stopImmediatePropagation(); }, true));
  const { change, socket } = await servePlannedGoal(page, messages);
  await page.goto("/app/#/threads/ag-1/G1/talk");
  const scroller = page.locator(phoneViewport(page) ? ".phone-main" : ".agent-talk-turns"), top = () => scroller.evaluate((el) => el.scrollTop);
  const settled = () => page.evaluate(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))));
  if (!phoneViewport(page)) await expect(page.getByTestId("thread-linked")).toHaveCount(2);
  await socket();
  await expect.poll(top).toBeGreaterThan(2000);
  await scroller.evaluate((el) => { el.scrollTop = Math.round(el.scrollHeight / 2); });
  await expect(page.getByTestId("talk-jump")).toBeVisible();
  await settled();
  const read = await top();
  await scroller.evaluate((el) => { (window as unknown as { holdScroll?: boolean }).holdScroll = true; el.scrollTop += 300; });
  messages.push({ role: "assistant", content: "마지막 확인도 끝났어요.", id: "later", timestamp: now });
  await change(() => {}, { source: "talk", kind: "message", id: "ag-1", at: now });
  await expect(page.locator('[data-thread-key="later"]')).toHaveCount(1);
  await settled();
  expect(Math.abs((await top()) - read - 300)).toBeLessThanOrEqual(1);
});

test("going to the latest while this device's copy is shown lets the thread follow its end again later", async ({ page }) => {
  await servePlannedGoal(page, longTalk("ag-1", Math.floor(Date.now() / 1000)).messages.map((message, i) => ({ ...message, id: `m${i}` })));
  await page.goto("/app/#/threads/ag-1/G1/talk");
  const scroller = page.locator(phoneViewport(page) ? ".phone-main" : ".agent-talk-turns"), jump = page.getByTestId("talk-jump"), copy = page.getByTestId("talk-copy");
  const settled = () => page.evaluate(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))));
  if (!phoneViewport(page)) await expect(page.getByTestId("thread-linked")).toHaveCount(2);
  await expect.poll(() => scroller.evaluate((el) => el.scrollTop)).toBeGreaterThan(2000);
  await scroller.evaluate((el) => { el.scrollTop = Math.round(el.scrollHeight / 2); });
  await expect(jump).toBeVisible();
  await settled();
  await leaveTalk(page);
  let give = () => {};
  const held = new Promise<void>((resolve) => (give = resolve));
  await page.route((url) => url.pathname === talkPath("G1"), async (route) => { await held; await route.fallback(); });
  await page.goBack();
  await expect(copy).toBeVisible();
  await jump.click();
  await expect(jump).toHaveCount(0);
  give();
  await expect(copy).toHaveCount(0);
  await settled();
  await scroller.evaluate((el) => { el.scrollTop = el.scrollHeight - el.clientHeight - 100; });
  await expect(jump).toBeVisible();
  const size = page.viewportSize()!;
  await page.setViewportSize({ ...size, height: size.height + 200 });
  await expect(jump).toHaveCount(0);
});

test("the item endpoint receives the same id after lost transport and a fresh id for the next instruction", async ({ page }) => {
  const posts: { path: string; body: TalkRequest }[] = [], messages: AgentTalkHistory["messages"] = [];
  await serveCore(page, {
    routes: [...LIST_ROUTES, ["item", "G1"]],
    onApi: async (route, url) => {
      if (route.request().method() === "POST" && url.pathname.endsWith("/talk")) {
        const body = route.request().postDataJSON() as TalkRequest;
        posts.push({ path: url.pathname, body });
        if (posts.length === 1) await route.abort();
        else if (posts.length === 4) await route.fulfill({ status: 409, json: { code: "goal_unavailable" } });
        else {
          messages.push({ role: "user", id: sentMessageId("ag-1", body.id!), content: talkText(body), timestamp: 1800000000 + posts.length });
          await route.fulfill({ contentType: "text/event-stream", body: 'event: done\ndata: {}\n\n' });
        }
        return true;
      }
      if (url.pathname !== talkPath("G1")) return false;
      await route.fulfill({ json: { agent: "ag-1", session_id: "conv-G1", messages } });
      return true;
    },
  });
  await page.goto("/app/#/talk/ag-1");
  await openList(page);
  await goal(page, "G1").click();
  const thread = page.getByTestId("goal-thread"), field = thread.locator("textarea");
  const send = async (words: string) => { await field.fill(words); await thread.locator(".talk-send").click(); };
  await send("first");
  await thread.getByTestId("talk-resend").click();
  await expect(thread.getByTestId("talk-unsent")).toHaveCount(0);
  await send("second");
  await expect(thread.getByTestId("talk-mine")).toHaveCount(2);
  await send("refused");
  await expect(field).toHaveValue("refused");
  expect(posts.map(p => [p.path, p.body.expected_agent, talkText(p.body)])).toEqual(["first", "first", "second", "refused"].map(text => [talkPath("G1"), "ag-1", text]));
  expect(posts[0].body.id).toBeTruthy();
  expect(posts[1].body.id).toBe(posts[0].body.id);
  expect(posts[2].body.id).not.toBe(posts[1].body.id);
});

// Quoting a goal's card points one message at that goal (lina#800). The history takes the sent line over from this app
// while a press is on the goal it names (lina#1479).
test("a quoted goal card takes one message, whose goal name opens it while the history takes the line over", async ({ page }) => {
  const now = Math.floor(Date.now() / 1000), messages: AgentTalkHistory["messages"] = [{ role: "assistant", content: "순서를 확인하는 중이에요.", id: "a", timestamp: now - 60 }, { role: "assistant", content: "", id: "card", timestamp: now - 30, ref: { kind: "item", id: "G1" } }];
  let takeOver = () => {};
  const held = new Promise<void>((resolve) => (takeOver = resolve));
  await serveCore(page, {
    routes: [...LIST_ROUTES, ["item", "G1"]],
    onApi: async (route, url) => {
      if (url.pathname === talkPath("G1") && route.request().method() === "POST") {
        const body = route.request().postDataJSON() as TalkRequest;
        messages.push({ role: "user", id: sentMessageId("ag-1", body.id!), content: talkText(body), timestamp: now, ref: { kind: "item", id: "G1" }, to_goal: true });
        await route.fulfill({ contentType: "text/event-stream", body: "event: done\ndata: {}\n\n" });
        return true;
      }
      if (url.pathname !== agentTalkPath("ag-1")) return false;
      if (messages.some((message) => message.to_goal)) await held;
      await route.fulfill({ json: { agent: "ag-1", session_id: "app-ag-1", messages } });
      return true;
    },
  });
  await page.goto("/app/#/talk/ag-1");
  const quote = page.getByRole("button", { name: "릴리스 노트 정리 인용" }), target = page.getByTestId("talk-target");
  await quote.click();
  await expect(quote).toHaveAttribute("aria-pressed", "true");
  await expect(target).toContainText("릴리스 노트 정리");
  await expect(page.getByTestId("doing-line")).toHaveCount(0);
  const field = page.getByRole("textbox", { name: "메시지" });
  await expect(field).toBeInViewport();
  await field.fill("깨지는 변경은 맨 위에 올려 주세요");
  await page.getByRole("button", { name: "보내기" }).click();
  await expect(page.getByTestId("talk-mine").filter({ hasText: "깨지는 변경은 맨 위에 올려 주세요" })).toHaveCount(1);
  await expect(target).toHaveCount(0);
  await expect(page.getByTestId("doing-line")).toContainText("릴리스 노트 정리");
  await expect(page.locator(".talk-form")).not.toContainText("보낼 곳");
  await page.getByTestId("talk-to-goal").hover();
  await page.mouse.down();
  messages[0] = { ...messages[0], content: "순서를 확인해 두었어요." };
  takeOver();
  await expect(page.getByTestId("talk-reply")).toHaveText(/확인해 두었어요/);
  await page.mouse.up();
  await expect(page).toHaveURL(/#\/talk\/ag-1\/items\/G1$/);
  await expect(page.getByTestId("side-panel")).toContainText("릴리스 노트 정리");
});

test("an agent history returned in place of a goal never opens the goal composer", async ({ page }) => {
  await serveCore(page, {
    routes: [...LIST_ROUTES, ["item", "G1"]],
    onApi: async (route, url) => {
      if (url.pathname !== talkPath("G1")) return false;
      await route.fulfill({ json: { agent: "ag-1", session_id: "ordinary", messages: [{ role: "assistant", content: "wrong conversation", id: "a", timestamp: 1 }] } });
      return true;
    },
  });
  await page.goto("/app/#/threads/ag-1/G1");
  await expect(page.getByText("지난 대화를 읽지 못함")).toBeVisible();
  await expect(page.locator("textarea")).toHaveCount(0);
  await expect(page.getByText("wrong conversation")).toHaveCount(0);
});

test("a narrow goal list returns to the previous scroll position and the full Desk date fits", async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 520 });
  await page.goto(`${APP}#/threads`);
  const main = page.locator(".phone-main");
  const last = list(page).locator(".goal-row a").last();
  await last.scrollIntoViewIfNeeded();
  const position = await main.evaluate(el => el.scrollTop);
  expect(position).toBeGreaterThan(0);
  await last.click();
  await expect(page.getByTestId("goal-thread")).toBeVisible();
  await backToList(page);
  await expect.poll(() => main.evaluate(el => el.scrollTop)).toBe(position);
  await page.goto(`${APP}#/desk`);
  const date = page.locator(".desk-entry time").first();
  await expect(date).toBeVisible();
  expect(await date.evaluate(el => el.getBoundingClientRect().right <= innerWidth && el.scrollWidth <= el.clientWidth + 1)).toBe(true);
});

for (const [name, hash, shown] of [["goal list", "#/threads", "goal-list"], ["goal thread", "#/threads/ag-1/G1", "goal-thread"]] as const) test(`phone ${name} puts search on the correct surface and never shows a menu`, async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(`${APP}${hash}`);
  await expect(page.getByTestId(shown)).toBeVisible();
  await expect(page.locator(".navbar .menu-button")).toHaveCount(0);
  const root = shown === "goal-list";
  await expect(page.getByTestId("tab-bar")).toHaveCount(root ? 1 : 0);
  await expect(page.getByTestId("back")).toHaveCount(root ? 0 : 1);
  const button = page.locator(root ? ".app-sidebar" : ".navbar").getByRole("button", { name: "검색" });
  await button.click();
  await expect(page.getByTestId("search-palette").getByRole("textbox")).toBeFocused();
  await page.goBack();
  await expect.poll(() => new URL(page.url()).hash).toBe(hash);
  await expect(page.getByTestId(shown)).toBeVisible();
});

test("at 320 px a goal thread's title has all the room its header's four buttons leave", async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 568 });
  await page.goto(`${APP}#/threads/ag-1/G1`);
  const bar = page.locator(".navbar"), title = bar.getByRole("heading");
  await expect(title).toBeVisible();
  const buttons = await bar.locator("a, button:not(h1 *)").evaluateAll((all) => all.map((el) => el.getBoundingClientRect().width));
  expect(buttons).toEqual([44, 44, 44, 44]);
  expect((await title.boundingBox())!.width).toBeGreaterThanOrEqual(320 - 4 * 44 - 8);
});

test("reading a goal preserves the ordinary chat's message position", async ({ page }) => {
  const talk = longTalk("ag-1", Math.floor(Date.now() / 1000));
  await serveCore(page, {
    talk, routes: [...LIST_ROUTES, ["item", "G1"]],
    onApi: async (route, url) => {
      if (url.pathname !== talkPath("G1")) return false;
      await route.fulfill({ json: { ...talk, session_id: "conv-G1", messages: talk.messages.slice(0, 2) } });
      return true;
    },
  });
  await page.goto("/app/#/talk/ag-1");
  const scroller = page.locator(phoneViewport(page) ? ".phone-main" : ".agent-talk-turns");
  const top = () => scroller.evaluate(el => el.scrollTop);
  await expect.poll(top).toBeGreaterThan(2000);
  await scroller.evaluate(el => { el.scrollTop = 1600; });
  await expect(page.locator(".talk-jump").first()).toBeVisible();
  await openList(page);
  await goal(page, "G1").click();
  await page.getByTestId("goal-talk-open").click();
  await expect(page.getByTestId("goal-thread").getByTestId("talk-reply")).toBeVisible();
  await openThreadMenu(page);
  await page.getByRole("link", { name: "Pesk 일반 대화" }).click();
  await expect(page.getByTestId("agent-talk").getByTestId("talk-reply")).toHaveCount(talk.messages.length / 2);
  await expect.poll(top).toBeCloseTo(1600, 0);
});

test("the full goal row opens its thread and related work appears on hover, keyboard focus or a phone hold", async ({ page }) => {
  const phone = phoneViewport(page);
  await page.goto(`${APP}${phone ? "#/threads" : "#/threads/ag-1/G1"}`);
  await expect(list(page)).toBeVisible();
  const shown = (id: string) => list(page).locator(`[data-goal="${id}"] > button`).evaluate(el => getComputedStyle(el).opacity === "1" && getComputedStyle(el).pointerEvents !== "none");
  await page.mouse.move(0, 0);
  for (const id of ["G1", "G2", "G12"]) {
    expect(await shown(id), id).toBe(false);
    expect(await goal(page, id).evaluate(a => a.getBoundingClientRect().width === a.parentElement!.getBoundingClientRect().width)).toBe(true);
  }
  if (phone) {
    await related(page, "G2");
    await expect.poll(() => shown("G2")).toBe(true);
    expect(await shown("G1")).toBe(false);
    return;
  }
  await list(page).locator('[data-goal="G2"]').hover();
  await expect.poll(() => shown("G2"), "under the pointer").toBe(true);
  await page.mouse.move(0, 0);
  await expect.poll(() => shown("G2"), "after the pointer left").toBe(false);
  await goal(page, "G2").focus();
  await expect.poll(() => shown("G2"), "with the keyboard on its row").toBe(true);
});

test("todo titles fit their rows without clipping or reaching the next title", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(`${APP}&todos=many&finished=many&chat=long#/todos`);
  const titles = page.locator(".todo-line .title");
  await expect(titles.filter({ hasText: "카드 번호" })).toBeVisible();
  const rows = await titles.evaluateAll(all => all.map(title => {
    const range = document.createRange();
    range.selectNodeContents(title);
    const box = title.closest(".todo-line")!.getBoundingClientRect();
    const text = range.getBoundingClientRect();
    return { title: title.textContent, fits: title.scrollHeight <= title.clientHeight + 1 && text.top >= box.top && text.bottom <= box.bottom };
  }));
  expect(rows.filter(row => !row.fits)).toEqual([]);
});

test("synthetic last messages and todo goal tags fit in full at phone and desktop widths", async ({ page }, info) => {
  for (const width of [390, 1024, 1440]) {
    await page.setViewportSize({ width, height: 844 });
    // The desktop task list leaves the first preview's unread dot in place, reducing its available width.
    await page.goto(`${APP}&chats=demo&todos=prepared${width === 390 ? "#/talk" : "#/todos"}`);
    const first = list(page).getByTestId("goal-talk-0").getByTestId("talk-preview");
    await expect(first).toHaveText("변경 목록을 모으는 중이에요. 배포 순서는 답을 기다려요.");
    await expect(list(page).getByTestId("goal-talk-2").getByTestId("talk-preview")).toHaveText("금요일까지 정리해서 올릴게요.");
    await page.evaluate(async () => { await document.fonts.ready; });
    const previews = await list(page).getByTestId("talk-preview").evaluateAll(all => all.map(el => {
      const box = el.getBoundingClientRect(), row = el.closest("a")!.getBoundingClientRect();
      const name = el.closest("a")!.querySelector(".goal-agent-title")!.getBoundingClientRect();
      return { text: el.textContent, lines: box.height / parseFloat(getComputedStyle(el).lineHeight),
        fits: Math.abs(name.left - box.left - 8) <= 1 && el.scrollWidth <= el.clientWidth + 1 && el.scrollHeight <= el.clientHeight + 1 && box.top >= name.bottom && box.bottom <= row.bottom };
    }));
    expect.soft(previews.filter(p => !p.fits || p.lines > 2), `previews at ${width}`).toEqual([]);
    await page.goto(`${APP}&chats=demo&todos=many&chat=long#/todos`);
    const tag = page.locator(".todo-goal").filter({ hasText: "결제 화면 개편" }).first();
    await expect(tag).toHaveText("결제 화면 개편: 카드사별 실패 문구와 다시 시도 버튼 정리");
    expect(await tag.getAttribute("title")).toBe(await tag.textContent());
    const clipped = await page.locator(".todo-goal").evaluateAll(tags => tags.filter(el => {
      const box = el.getBoundingClientRect(), row = el.closest("button")!, title = row.querySelector(".title")!.getBoundingClientRect();
      return el.scrollWidth > el.clientWidth + 1 || el.scrollHeight > el.clientHeight + 1 ||
        box.right > row.getBoundingClientRect().right || (box.top < title.bottom && box.left < title.right);
    }).map(el => el.textContent));
    expect.soft(clipped, `tags at ${width}`).toEqual([]);
    await page.screenshot({ path: info.outputPath(`todos-${width}.png`) });
  }
});

test("phone todo controls and goal rename have real 44px targets", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  for (const [hash, selector, required] of [["#/todos", ".todo-line button, .quick-add-form :is(input, select, button)", ".todo-line button.is-checkbox"], ["#/threads/ag-1/G1", ".thread-title button", ".thread-title button.detail-title-edit"]]) {
    await page.goto(`${APP}&todos=many${hash}`);
    const controls = page.locator(selector);
    await expect(page.locator(required).first()).toBeVisible();
    expect.soft(await controls.evaluateAll(all => [...new Set(all.filter(el => {
      const box = el.getBoundingClientRect();
      return Math.min(box.width, box.height) < 44;
    }).map(el => el.className))])).toEqual([]);
  }
});

test("quick add keeps the title primary beside compact assignee and date controls", async ({ page }) => {
  await page.goto(`${APP}#/todos`);
  const form = page.getByTestId("todo-quick-add"), title = form.getByRole("textbox", { name: "할 일", exact: true });
  const date = form.getByLabel("마감일"), agent = form.getByRole("combobox");
  await expect(title).toBeVisible();
  for (const field of [date, agent]) {
    const box = (await field.boundingBox())!, input = (await title.boundingBox())!;
    expect(box.width).toBeLessThan(input.width);
    expect(box.width).toBeLessThanOrEqual(88);
    expect(Math.abs(box.y - input.y)).toBeLessThan(1);
  }
  await agent.selectOption({ index: 1 });
  await date.fill("2027-12-19");
  await expect(form).toContainText("12월 19일");
  await expect(date).toHaveValue("2027-12-19");
  await date.fill("");
  await expect(form).not.toContainText("12월 19일");
});

test("a goal row is one line with its state at the right, 40 px tall and 48 px on a phone, and a title too long for the line wraps whole", async ({ page }) => {
  const phone = phoneViewport(page);
  // A phone's line holds this fixture's long title, so the phone is the narrowest the app supports.
  if (phone) await page.setViewportSize({ width: 320, height: 568 });
  await page.goto(`${APP}&todos=many${phone ? "#/threads" : "#/threads/ag-1/G1"}`);
  await expect(goal(page, "G2")).toBeVisible();
  const rows = await list(page).locator("[data-goal]").evaluateAll(all => all.map(row => {
    const words = document.createRange(), title = row.querySelector("a span")!.getBoundingClientRect(), state = row.querySelector("a small")!.getBoundingClientRect();
    words.selectNodeContents(row.querySelector("a span")!);
    const lines = new Set([...words.getClientRects()].map(line => Math.round(line.top))).size;
    return { id: row.getAttribute("data-goal"), height: row.getBoundingClientRect().height, lines, beside: state.left >= title.right - 1 && state.top >= title.top - 1 && state.bottom <= title.bottom + 1 };
  }));
  const fits = rows.filter(row => row.lines === 1), long = rows.find(row => row.id === "G2")!;
  expect(fits.length).toBeGreaterThan(3);
  expect(fits.map(row => row.height), "rows whose title fits").toEqual(fits.map(() => (phone ? 48 : 40)));
  expect(rows.filter(row => !row.beside).map(row => row.id), "rows whose state is not beside the title").toEqual([]);
  expect(long.lines, "lines of the long title").toBeGreaterThan(1);
  // Real messages can exceed two lines. Goal titles must wrap in full.
  expect(await findClippedText(list(page), ".talk-preview")).toEqual([]);
});

test("the goal list is 340 px wide and 296 px through 1120 px, and its head is one 60 px band at every wide width", async ({ page }) => {
  test.skip(phoneViewport(page), "wide layout only");
  for (const [width, wide] of [[900, 296], [1119, 296], [1120, 296], [1121, 340], [1440, 340], [1600, 340]] as const) {
    await page.setViewportSize({ width, height: 720 });
    await page.goto(`${APP}#/threads/ag-1/G1`);
    await expect(list(page)).toBeVisible();
    const shape = await list(page).evaluate(el => ({ list: el.getBoundingClientRect().width, head: el.querySelector(".goals-head")!.getBoundingClientRect().height, tabs: el.querySelectorAll(".underline-tabs").length }));
    expect(shape, `at ${width}`).toEqual({ list: wide, head: 60, tabs: 0 });
  }
});

test("on a wide window related work stands beside its row, inside the window, with the progress link, the open question and each plan step's state", async ({ page }) => {
  test.skip(phoneViewport(page), "wide layout only");
  // Short enough that the lower rows leave no room under them and the list scrolls.
  await page.setViewportSize({ width: 1280, height: 620 });
  await page.goto(`${APP}#/talk/ag-1`);
  const panel = list(page).getByTestId("goal-solo");
  const place = (id: string) => panel.evaluate((el, row) => {
    const box = el.getBoundingClientRect(), at = document.querySelector(`[data-goal="${row}"]`)!.getBoundingClientRect(), middle = at.top + at.height / 2;
    return { beside: Math.abs(box.left - el.closest("nav")!.getBoundingClientRect().right) <= 8, level: box.top < middle && middle < box.bottom, inside: box.top >= 0 && box.bottom <= innerHeight && box.right <= innerWidth, below: Math.round(middle - box.top) };
  }, id);
  await (await related(page, "G1")).click();
  await expect(panel.getByRole("link", { name: "진행 상황과 결과물" })).toHaveAttribute("href", "#/goals/G1");
  await expect(panel.getByRole("link", { name: "배포를 금요일 오후에 할지 결정 필요" }).locator(".state-pill")).toHaveText("답 대기");
  await expect(panel.getByRole("list", { name: "계획" }).getByRole("listitem").locator(".state-pill")).toHaveText(["진행 중"]);
  const upper = await place("G1");
  expect(upper).toMatchObject({ beside: true, level: true, inside: true });
  // The panel goes with its row when the list scrolls.
  const rowTop = await goal(page, "G1").evaluate(el => el.getBoundingClientRect().top);
  await list(page).locator(".goals-body").evaluate(el => { el.scrollTop = 40; });
  expect(await goal(page, "G1").evaluate(el => el.getBoundingClientRect().top)).toBeLessThan(rowTop);
  await expect.poll(() => place("G1")).toEqual(upper);
  await (await related(page, "G2")).click();
  await expect(panel.getByRole("list", { name: "계획" }).getByRole("listitem")).toHaveCount(3);
  await expect.poll(() => place("G2")).toMatchObject({ beside: true, level: true, inside: true });
  expect((await place("G2")).below, "the row is lower on a panel the window's foot holds up").toBeGreaterThan(upper.below);
});

test("Escape closes the goal thread's menu and leaves the related work open under it", async ({ page }) => {
  test.skip(phoneViewport(page), "a phone's thread has no menu");
  await page.goto(`${APP}#/threads/ag-1/G1`);
  // The message field takes the focus once the history is read.
  await expect(page.locator(".agent-talk-form textarea")).toBeFocused();
  await goal(page, "G1").focus();
  await page.keyboard.press("Shift+F10");
  await page.keyboard.press("Enter");
  const panel = list(page).getByTestId("goal-solo"), menu = page.getByTestId("thread-menu");
  await expect(panel).toBeVisible();
  // By keyboard: WebKit gives a clicked button no focus.
  await menu.focus();
  await page.keyboard.press("Enter");
  await expect(page.getByTestId("thread-detail")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("thread-detail")).toHaveCount(0);
  await expect(menu).toBeFocused();
  await expect(panel).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(panel).toHaveCount(0);
});

test("on a wide window a right-click on a goal or Shift+F10 opens its menu, whose entries open related work, quote the goal in chat and rename it", async ({ page }) => {
  test.skip(phoneViewport(page), "wide layout only");
  await page.goto(`${APP}#/talk/ag-2`);
  const row = goal(page, "G1"), menu = page.getByRole("menu", { name: "릴리스 노트 정리" }), entries = menu.getByRole("menuitem"), panel = list(page).getByTestId("goal-solo");
  const before = page.url();
  await row.click({ button: "right" });
  // The row is marked as the chosen one, and its state keeps the room the link button takes on hover.
  const whole = list(page).locator('[data-goal="G1"]');
  await expect(whole.getByRole("button", { includeHidden: true })).toHaveCSS("opacity", "0");
  const line = (await row.boundingBox())!, pill = (await row.locator(".state-pill").boundingBox())!;
  expect(line.x + line.width - pill.x - pill.width).toBeCloseTo(12, 0);
  const tint = await page.evaluate(() => {
    const probe = document.body.appendChild(document.createElement("i"));
    probe.style.background = "var(--flat-select)";
    const color = getComputedStyle(probe).backgroundColor;
    probe.remove();
    return color;
  });
  await expect(whole).toHaveCSS("background-color", tint);
  await expect(entries).toHaveText(["관련 작업 보기", "대화에 인용", "이름 바꾸기"]);
  await expect(page).toHaveURL(before);
  await expect(entries.nth(0)).toBeFocused();
  // The arrow keys go round, and Escape gives the focus back to the row.
  await page.keyboard.press("ArrowUp");
  await expect(entries.nth(2)).toBeFocused();
  await page.keyboard.press("ArrowDown");
  await expect(entries.nth(0)).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(menu).toHaveCount(0);
  await expect(row).toBeFocused();
  await page.keyboard.press("Shift+F10");
  await page.keyboard.press("Enter");
  await expect(panel).toContainText("진행 상황과 결과물");
  await expect(row).toBeFocused();
  // With only related work open the row stays the chosen one, and its button is there on hover or focus alone.
  const toggle = whole.getByRole("button", { includeHidden: true });
  await expect(toggle).toHaveCSS("opacity", "1");
  await page.getByRole("textbox", { name: "메시지" }).focus();
  await page.mouse.move(900, 500);
  await expect(toggle).toHaveCSS("opacity", "0");
  await expect(whole).toHaveCSS("background-color", tint);
  await whole.hover();
  await expect(toggle).toHaveCSS("opacity", "1");
  // The button is part of the row for a right-click, and a right-click on another row moves the menu there.
  await toggle.click({ button: "right" });
  await expect(menu).toBeVisible();
  await goal(page, "G2").click({ button: "right" });
  await expect(page.getByTestId("goal-menu")).toHaveAttribute("aria-label", "결제 화면 개편");
  await page.keyboard.press("Escape");
  await row.focus();
  // Escape in the menu leaves the related work that is open; a press elsewhere closes the menu too.
  await page.keyboard.press("Shift+F10");
  await expect(entries.nth(0)).toHaveText("관련 작업 닫기");
  await page.keyboard.press("Escape");
  await expect(panel).toBeVisible();
  await page.keyboard.press("Shift+F10");
  await list(page).getByRole("heading", { name: "홈" }).click();
  await expect(menu).toHaveCount(0);
  // Renaming happens in the row: Escape keeps the name, Enter saves it, and the row takes the focus back.
  const name = list(page).getByRole("textbox", { name: "목표 이름" });
  const rename = async (text: string, key: string) => {
    await row.focus();
    await page.keyboard.press("Shift+F10");
    await entries.nth(2).click();
    await expect(name).toBeFocused();
    await name.fill(text);
    await name.press(key);
    await expect(name).toHaveCount(0);
    await expect(row).toBeFocused();
  };
  await rename("바뀌지 않을 이름", "Escape");
  await expect(row).toContainText("릴리스 노트 정리");
  await rename("릴리스 노트 정리 2", "Enter");
  await expect(row).toContainText("릴리스 노트 정리 2");
  // The quote points the next message of the goal's agent at the goal.
  await page.keyboard.press("Shift+F10");
  await page.getByRole("menuitem", { name: "대화에 인용" }).click();
  await expect(page).toHaveURL(/#\/talk\/ag-1$/);
  await expect(page.getByTestId("talk-target")).toContainText("릴리스 노트 정리 2");
  await expect(page.getByRole("textbox", { name: "메시지" })).toBeFocused();
});

// A chat that opens takes the cursor, so a test that moves the focus waits for that first.
const chatReady = (page: Page) => expect(page.getByTestId("agent-talk").getByRole("textbox", { name: "메시지" })).toBeFocused();
const openMenu = async (page: Page, id: string) => {
  await goal(page, id).focus();
  await page.keyboard.press("Shift+F10");
  await expect(page.getByTestId("goal-menu")).toBeVisible();
};

test("a refused rename keeps its field, the typed name and the reason in the row, also after its group is folded or filtered out", async ({ page }) => {
  test.skip(phoneViewport(page), "wide layout only");
  let refuse = true;
  const sent: string[] = [];
  await serveCore(page, { routes: LIST_ROUTES, onApi: async (route, url, source) => {
    if (route.request().method() !== "POST" || url.pathname !== titlePath("G1")) return false;
    sent.push(route.request().postDataJSON().title);
    if (refuse) await route.fulfill({ status: 403, json: { error: { code: "not_owner_device", message: "refused" } } });
    else {
      const item = await source.read("item", "G1");
      await route.fulfill({ json: item.kind === "data" ? item.data : null });
    }
    return true;
  } });
  await page.goto("/app/#/talk/ag-1");
  await chatReady(page);
  const row = goal(page, "G1"), name = list(page).getByRole("textbox", { name: "목표 이름" }), error = list(page).getByRole("alert");
  const box = async (of: typeof name) => (await of.boundingBox())!;
  const rename = async (text: string) => {
    await openMenu(page, "G1");
    await page.getByRole("menuitem", { name: "이름 바꾸기" }).click();
    await expect(name).toBeFocused();
    const { width } = await box(name);
    await name.fill(text);
    return width;
  };
  const width = await rename("거절될 이름");
  await name.press("Enter");
  await expect(error).toHaveText("이 기기에서는 바꿀 수 없음");
  await expect(name).toHaveValue("거절될 이름");
  await expect(name).toBeFocused();
  const field = await box(name);
  expect(field.width).toBeCloseTo(width, 0);
  expect((await box(error)).y).toBeGreaterThanOrEqual(field.y + field.height);
  await name.press("Escape");
  await expect(row).toContainText("릴리스 노트 정리");
  await expect(error).toHaveCount(0);
  await expect(row).toBeFocused();

  await rename("다시 거절될 이름");
  await name.press("Enter");
  await expect(error).toBeVisible();
  refuse = false;
  await name.fill("받아들일 이름");
  await name.press("Enter");
  await expect(name).toHaveCount(0);
  await expect(row).toBeFocused();
  expect(sent).toEqual(["거절될 이름", "다시 거절될 이름", "받아들일 이름"]);

  refuse = true;
  await rename("접어 둔 이름");
  const group = list(page).locator(".goal-group", { has: page.getByTestId("goal-talk-0") }).locator(".goal-fold");
  await group.click();
  await expect(group).toHaveAttribute("aria-expanded", "false");
  await expect.poll(() => sent.at(-1)).toBe("접어 둔 이름");
  await group.click();
  await expect(name).toHaveValue("접어 둔 이름");
  await expect(error).toHaveText("이 기기에서는 바꿀 수 없음");
  await list(page).locator(".goal-filters button").nth(2).click();
  await expect(name).toHaveCount(0);
  await list(page).locator(".goal-everyone").click();
  await expect(name).toHaveValue("접어 둔 이름");
  await expect(error).toHaveText("이 기기에서는 바꿀 수 없음");
  // A goal opened from the list draws the list anew. The field stays, and leaves the cursor to the goal's chat.
  await goal(page, "G2").click();
  await expect(page).toHaveURL(/#\/threads\/ag-2\/G2$/);
  await expect(name).toHaveValue("접어 둔 이름");
  await expect(error).toHaveText("이 기기에서는 바꿀 수 없음");
  await expect(name).not.toBeFocused();
});

const refuseNames = async (page: Page) => {
  const sent: string[] = [];
  await serveCore(page, { routes: LIST_ROUTES, onApi: async (route, url) => {
    if (route.request().method() !== "POST" || url.pathname !== titlePath("G1")) return false;
    sent.push(route.request().postDataJSON().title);
    await route.fulfill({ status: 403, json: { error: { code: "not_owner_device", message: "refused" } } });
    return true;
  } });
  await page.goto("/app/#/talk/ag-1");
  await chatReady(page);
  return sent;
};
const refusedName = async (page: Page, text: string) => {
  const name = list(page).getByRole("textbox", { name: "목표 이름" });
  await openMenu(page, "G1");
  await page.getByRole("menuitem", { name: "이름 바꾸기" }).click();
  await name.fill(text);
  await name.press("Enter");
  await expect(list(page).getByRole("alert")).toBeVisible();
  return name;
};

test("leaving a name field after a refusal opens the goal pressed and does not send the same name again", async ({ page }) => {
  test.skip(phoneViewport(page), "wide layout only");
  const sent = await refuseNames(page), name = await refusedName(page, "거절될 이름");
  await goal(page, "G2").click();
  await expect(page).toHaveURL(/#\/threads\/ag-2\/G2$/);
  await expect(name).toHaveValue("거절될 이름");
  await name.focus();
  await goal(page, "G3").focus();
  await expect(name).not.toBeFocused();
  expect(sent).toEqual(["거절될 이름"]);
});

test("related work stays at its row while the goal's name is being changed", async ({ page }) => {
  test.skip(phoneViewport(page), "wide layout only");
  await refuseNames(page);
  const panel = page.getByTestId("goal-solo");
  await openMenu(page, "G1");
  await page.keyboard.press("Enter");
  await expect(panel).toBeVisible();
  const name = await refusedName(page, "거절될 이름");
  await expect(panel).not.toHaveAttribute("data-loose");
  // Another goal draws the list and the panel anew.
  await goal(page, "G2").click();
  await expect(page).toHaveURL(/#\/threads\/ag-2\/G2$/);
  await expect(name).toBeVisible();
  await expect(panel).not.toHaveAttribute("data-loose");
  await expect(panel).toHaveAttribute("style", /top: \d/);
  await panel.getByRole("button").focus();
  await page.keyboard.press("Enter");
  await expect(panel).toHaveCount(0);
  await expect(name).toBeFocused();
});

test("an unfinished goal name does not outlast this device's token", async ({ page }) => {
  test.skip(phoneViewport(page), "wide layout only");
  await refuseNames(page);
  const name = await refusedName(page, "거절될 이름"), entry = page.getByTestId("token-entry");
  await page.evaluate(() => { location.hash = "#/settings/devices"; });
  await page.getByTestId("forget-device").click();
  await entry.locator("input").fill("another-token");
  await entry.getByRole("button", { name: "들어가기", exact: true }).click();
  await expect(entry).toHaveCount(0);
  await page.evaluate(() => { location.hash = "#/talk/ag-1"; });
  await expect(goal(page, "G2")).toBeVisible();
  await expect(name).toHaveCount(0);
  await expect(goal(page, "G1")).toBeVisible();
  // Nor does the reason for its refusal.
  await openMenu(page, "G1");
  await page.getByRole("menuitem", { name: "이름 바꾸기" }).click();
  await expect(name).toBeVisible();
  await expect(list(page).getByRole("alert")).toHaveCount(0);
});

test("the row takes the focus when the window leaves its open menu or its related work closes from inside", async ({ page }) => {
  test.skip(phoneViewport(page), "wide layout only");
  await page.goto(`${APP}#/talk/ag-1`);
  await chatReady(page);
  const row = goal(page, "G1"), menu = page.getByTestId("goal-menu"), panel = list(page).getByRole("region", { name: "릴리스 노트 정리 · 관련 작업" });
  await openMenu(page, "G1");
  await page.evaluate(() => window.dispatchEvent(new Event("blur")));
  await expect(menu).toHaveCount(0);
  await expect(row).toBeFocused();
  for (const close of ["button", "Escape"]) {
    await openMenu(page, "G1");
    await page.keyboard.press("Enter");
    await expect(panel).toBeVisible();
    if (close === "button") { await panel.getByRole("button").focus(); await page.keyboard.press("Enter"); }
    else { await panel.getByRole("link").first().focus(); await page.keyboard.press("Escape"); }
    await expect(panel).toHaveCount(0);
    await expect(row).toBeFocused();
  }
});

test("quoting a goal from its row drops a saved page attached to the draft", async ({ page }) => {
  test.skip(phoneViewport(page), "wide layout only");
  await page.goto(`${APP}#/talk/ag-1`);
  await chatReady(page);
  await page.getByTestId("talk-quote-open").click();
  await page.getByTestId("talk-quote-option").first().click();
  await expect(page.getByTestId("talk-quote")).toBeVisible();
  await openMenu(page, "G1");
  await page.getByRole("menuitem", { name: "대화에 인용" }).click();
  await expect(page.getByTestId("talk-target")).toContainText("릴리스 노트 정리");
  await expect(page.getByTestId("talk-quote")).toHaveCount(0);
});

test("a name still being saved, or refused, leaves another goal's name field alone", async ({ page }) => {
  test.skip(phoneViewport(page), "wide layout only");
  let answer!: () => void;
  const held = new Promise<void>(done => { answer = done; });
  let asked!: () => void;
  const saving = new Promise<void>(done => { asked = done; });
  await serveCore(page, { routes: LIST_ROUTES, onApi: async (route, url) => {
    if (route.request().method() !== "POST" || url.pathname !== titlePath("G1")) return false;
    asked();
    await held;
    await route.fulfill({ status: 403, json: { error: { code: "not_owner_device", message: "refused" } } });
    return true;
  } });
  await page.goto("/app/#/talk/ag-1");
  await chatReady(page);
  const field = (id: string) => list(page).locator(`[data-goal="${id}"]`).getByRole("textbox", { name: "목표 이름" });
  const rename = async (id: string, text: string) => {
    await goal(page, id).click({ button: "right" });
    await page.getByRole("menuitem", { name: "이름 바꾸기" }).click();
    await expect(field(id)).toBeFocused();
    await field(id).fill(text);
  };
  await rename("G1", "늦게 저장될 이름");
  await rename("G2", "쓰던 이름");
  await saving;
  answer();
  await expect(list(page).locator('[data-goal="G1"]').getByRole("alert")).toHaveText("이 기기에서는 바꿀 수 없음");
  await expect(field("G1")).toHaveValue("늦게 저장될 이름");
  await expect(field("G2")).toHaveValue("쓰던 이름");
  await expect(field("G2")).toBeFocused();
});

test("Search opened by its shortcut closes a goal's menu for good", async ({ page }) => {
  test.skip(phoneViewport(page), "wide layout only");
  await page.goto(`${APP}#/talk/ag-1`);
  await chatReady(page);
  await openMenu(page, "G1");
  await page.keyboard.press("Control+k");
  await expect(page.getByTestId("search-palette")).toBeVisible();
  await expect(page.getByTestId("goal-menu")).toHaveCount(0);
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("search-palette")).toHaveCount(0);
  await expect(page.getByTestId("goal-menu")).toHaveCount(0);
});

for (const [width, from, form] of [[1440, "#/talk/ag-1", null], [1440, "#/talk/ag-1/items/G1", "aside"], [1024, "#/talk/ag-1/items/G1", "page"], [900, "#/talk/ag-1/items/G1", "page"]] as const) {
  test(`quoting a goal at ${width}px on ${from} shows its agent's chat with the cursor in the field`, async ({ page }) => {
    test.skip(phoneViewport(page), "wide layout only");
    await page.setViewportSize({ width, height: 900 });
    await page.goto(`${APP}${from}`);
    const panel = page.getByTestId("side-panel");
    if (form) await expect(panel).toBeVisible();
    if (form === "page") await page.getByTestId("toggle-goals").click();
    if (form) await expect(panel).toHaveAttribute("data-form", form);
    if (form !== "page") await chatReady(page);
    await openMenu(page, "G1");
    await page.getByRole("menuitem", { name: "대화에 인용" }).click();
    await expect(page.getByTestId("agent-talk").getByTestId("talk-target")).toContainText("릴리스 노트 정리");
    await expect(page.getByTestId("agent-talk").getByRole("textbox", { name: "메시지" })).toBeFocused();
    // Only a panel that covers the chat gives way.
    await expect(panel).toHaveCount(form === "aside" ? 1 : 0);
  });
}

for (const [width, unfolded] of [[1440, false], [1024, false], [1024, true]] as const) {
  test(`quoting another agent's goal at ${width}px ${unfolded ? "beside an unfolded list leaves out" : "brings back"} the panel that chat had open`, async ({ page }) => {
    test.skip(phoneViewport(page), "wide layout only");
    await page.setViewportSize({ width, height: 900 });
    await page.goto(`${APP}#/talk/ag-1/items/G1`);
    const panel = page.getByTestId("side-panel");
    await expect(panel).toBeVisible();
    await page.locator('a[href$="#/talk/ag-2"]').first().click();
    await expect(page).toHaveURL(/#\/talk\/ag-2$/);
    await expect(panel).toHaveCount(0);
    await chatReady(page);
    if (unfolded) {
      await page.getByTestId("talk-panel").click();
      await page.getByTestId("toggle-goals").click();
      await expect(panel).toHaveAttribute("data-form", "page");
    }
    await openMenu(page, "G1");
    await page.getByRole("menuitem", { name: "대화에 인용" }).click();
    await expect(page.getByTestId("agent-talk").getByTestId("talk-target")).toContainText("릴리스 노트 정리");
    await expect(page.getByTestId("agent-talk").getByRole("textbox", { name: "메시지" })).toBeFocused();
    await expect(page).toHaveURL(unfolded ? /#\/talk\/ag-1$/ : /#\/talk\/ag-1\/items\/G1$/);
    if (unfolded) await expect(panel).toHaveCount(0);
    else await expect(panel).toHaveAttribute("data-form", "aside");
  });
}

test("a draft comes back with its goal, and quoting that goal from its row again sends it there once", async ({ page }) => {
  test.skip(phoneViewport(page), "wide layout only");
  const posts: string[] = [];
  await serveCore(page, { routes: [...LIST_ROUTES, ["item", "G1"]], onApi: async (route, url) => {
    if (route.request().method() !== "POST" || ![talkPath("G1"), agentTalkPath("ag-1")].includes(url.pathname)) return false;
    posts.push(url.pathname);
    await route.fulfill({ contentType: "text/event-stream", body: "event: done\ndata: {}\n\n" });
    return true;
  } });
  await page.goto("/app/#/talk/ag-1");
  const field = page.getByTestId("agent-talk").getByRole("textbox", { name: "메시지" }), quote = async () => {
    await openMenu(page, "G1");
    await page.getByRole("menuitem", { name: "대화에 인용" }).click();
    await expect(page.getByTestId("talk-target")).toContainText("릴리스 노트 정리");
  };
  await chatReady(page);
  await quote();
  await field.fill("남겨 둔 말");
  await list(page).getByTestId("goal-talk-1").locator("a").click();
  await expect(page).toHaveURL(/#\/talk\/ag-2$/);
  await list(page).getByTestId("goal-talk-0").locator("a").click();
  await expect(page.getByTestId("talk-target")).toContainText("릴리스 노트 정리");
  await expect(field).toHaveValue("남겨 둔 말");
  await chatReady(page);
  await quote();
  await page.getByRole("button", { name: "보내기", exact: true }).click();
  await expect.poll(() => posts).toEqual([talkPath("G1")]);
});

test("on a wide window a long mouse press stays a click, and a held finger opens the menu and leaves it open", async ({ page, browserName }) => {
  test.skip(phoneViewport(page), "wide layout only");
  await page.goto(`${APP}#/talk/ag-1`);
  await chatReady(page);
  const row = goal(page, "G1"), menu = page.getByTestId("goal-menu");
  // Longer than the 360 ms a hold takes.
  await row.click({ delay: 600 });
  await expect(page).toHaveURL(/#\/threads\/ag-1\/G1$/);
  await expect(menu).toHaveCount(0);
  if (browserName !== "chromium") return;
  const other = goal(page, "G2"), box = (await other.boundingBox())!, before = page.url();
  const cdp = await page.context().newCDPSession(page);
  await cdp.send("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [{ x: box.x + 40, y: box.y + box.height / 2 }] });
  await expect(menu).toBeVisible();
  await cdp.send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
  await expect(menu.getByRole("menuitem").first()).toBeFocused();
  await expect(page).toHaveURL(before);
  // An assistive tool can send a click without a press. Neither the hold nor the open menu may take it.
  await other.evaluate(el => el.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, detail: 1 })));
  await expect(page).toHaveURL(/#\/threads\/ag-2\/G2$/);
});

test("the click that follows a control+click leaves the goal's menu open and opens nothing", async ({ page }) => {
  test.skip(phoneViewport(page), "wide layout only");
  await page.goto(`${APP}#/talk/ag-1`);
  await chatReady(page);
  const row = goal(page, "G1"), menu = page.getByTestId("goal-menu"), before = page.url();
  await row.click({ button: "right" });
  await expect(menu.getByRole("menuitem").first()).toBeFocused();
  // Only macOS turns a control+click into a right-click, so the click WebKit sends after it is made here.
  expect(await row.evaluate(el => el.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, ctrlKey: true, detail: 1 })))).toBe(false);
  await expect(menu.getByRole("menuitem").first()).toBeFocused();
  await expect(page).toHaveURL(before);
  await page.keyboard.press("Escape");
  await row.click();
  await expect(page).toHaveURL(/#\/threads\/ag-1\/G1$/);
});

test("holding a goal on a phone or Space previews links until release and restores a previous solo", async ({ page }) => {
  await page.goto(`${APP}#/talk/ag-1`);
  await openList(page);
  const before = page.url(), row = goal(page, "G1"), panel = list(page).getByTestId("goal-solo");
  if (phoneViewport(page)) {
    await row.hover();
    await page.mouse.down();
    await expect(panel).toBeVisible();
    await page.mouse.up();
    await expect(panel).toHaveCount(0);
  }
  await expect(page).toHaveURL(before);
  const other = await related(page, "G2");
  await other.click();
  const phone = phoneViewport(page), opened = phone ? page.getByTestId("goal-related") : panel;
  await expect(opened.getByTestId("goal-plan").getByRole("list", { name: "계획" })).toBeVisible();
  await expect(opened).toContainText("결제 화면 개편");
  if (phone) {
    await page.getByTestId("page-back").click();
    await expect(opened).toHaveCount(0);
  }
  await row.focus();
  const rowTop = () => row.evaluate(el => el.getBoundingClientRect().top);
  const top = await rowTop();
  await page.keyboard.down("Space");
  await expect.soft(panel).toContainText("릴리스 노트 정리", { timeout: 800 });
  expect(await rowTop()).toBeCloseTo(top, 0);
  if (!phone) {
    await page.keyboard.up("Space");
    await expect(panel).toContainText("결제 화면 개편");
    await expect(other).toHaveAttribute("aria-pressed", "true");
    expect(await rowTop()).toBeCloseTo(top, 0);
  }
  // The linked goals take the accent's ink and the others keep theirs: every title and state stays readable.
  await expect(list(page).locator("[data-related]")).not.toHaveCount(0);
  await page.mouse.move(0, 0);
  await settledAnimations(page);
  const contrast = await list(page).locator(".goal-row").evaluateAll(rows => {
    const ctx = document.createElement("canvas").getContext("2d")!;
    const lum = () => ctx.getImageData(0, 0, 1, 1).data.slice(0, 3).reduce((sum, v, i) => {
      const c = v / 255;
      return sum + (c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4) * [0.2126, 0.7152, 0.0722][i];
    }, 0);
    return rows.flatMap(row => [...row.querySelectorAll("span,small")].map(node => {
      ctx.globalAlpha = 1;
      ctx.fillStyle = getComputedStyle(row.closest("nav")!).backgroundColor; ctx.fillRect(0, 0, 1, 1);
      ctx.fillStyle = getComputedStyle(row).backgroundColor; ctx.fillRect(0, 0, 1, 1);
      // A state stands on its own label, not on the row.
      ctx.fillStyle = getComputedStyle(node).backgroundColor; ctx.fillRect(0, 0, 1, 1);
      const bg = lum();
      ctx.globalAlpha = Number(getComputedStyle(row).opacity);
      ctx.fillStyle = getComputedStyle(node).color; ctx.fillRect(0, 0, 1, 1);
      const fg = lum();
      return (Math.max(bg, fg) + .05) / (Math.min(bg, fg) + .05);
    }));
  });
  console.log("Related work contrast (each title and state)", contrast);
  expect(Math.min(...contrast)).toBeGreaterThanOrEqual(4.5);
  if (phone) await page.keyboard.up("Space"); else await page.keyboard.press("Escape");
  await expect(panel).toHaveCount(0);
  await row.click();
  await expect(page.getByTestId("goal-thread")).toBeVisible();
  await backToList(page);
  await expect(panel).toHaveCount(0);
});

test("a phone's connection view has its own address and keeps the list, the goal and the draft", async ({ page }) => {
  test.skip(!phoneViewport(page), "The wide window keeps the card beside the list");
  const { width } = page.viewportSize()!, address = /#\/talk\?goal=G1&page=related$/;
  await page.setViewportSize({ width, height: 320 });
  await page.goto(`${APP}#/talk/ag-1`);
  await openList(page);
  await list(page).getByLabel("Pesk 목표만 보기").click();
  const main = page.locator(".phone-main"), view = page.getByTestId("goal-related"), back = page.getByTestId("page-back");
  await main.evaluate(el => { el.scrollTop = 40; });
  const open = await related(page, "G1"), top = await main.evaluate(el => el.scrollTop);
  expect(top).toBeGreaterThan(0);
  await open.click();
  await expect(page).toHaveURL(address);
  await expect(view).toContainText("릴리스 노트 정리");
  await expect(view.locator("summary")).toHaveText("계획");
  await expect(view.locator("header").getByRole("button")).toHaveCount(1);
  expect(await back.boundingBox()).toMatchObject({ width: 44, height: 44 });
  for (const target of await view.locator(".goal-related :is(a, summary)").filter({ visible: true }).all()) expect((await target.boundingBox())!.height, (await target.textContent())!).toBeGreaterThanOrEqual(44);
  await back.click();
  await expect(view).toHaveCount(0);
  await expect(list(page).getByLabel("Pesk 필터 해제")).toHaveAttribute("aria-pressed", "true");
  expect(await main.evaluate(el => el.scrollTop)).toBe(top);

  await (await related(page, "G1")).click();
  await page.reload();
  await expect(page).toHaveURL(address);
  await expect(view).toContainText("릴리스 노트 정리");

  await page.setViewportSize({ width: 1200, height: 800 });
  await expect(list(page).getByTestId("goal-solo")).toContainText("릴리스 노트 정리");
  await expect(view).toHaveCount(0);
  const field = page.getByRole("textbox", { name: "메시지" });
  await field.fill("보내지 않은 글");
  await page.setViewportSize({ width, height: 844 });
  await expect(view).toContainText("릴리스 노트 정리");
  await page.setViewportSize({ width: 1200, height: 800 });
  await expect(list(page).getByTestId("goal-solo")).toContainText("릴리스 노트 정리");
  await expect(field).toHaveValue("보내지 않은 글");

  // A card opened with its button has no address of its own until the window narrows.
  await list(page).getByRole("button", { name: "관련 작업 닫기", exact: true }).click();
  await expect(list(page).getByTestId("goal-solo")).toHaveCount(0);
  await (await related(page, "G1")).click();
  await expect(list(page).getByTestId("goal-solo")).toContainText("릴리스 노트 정리");

  await page.setViewportSize({ width, height: 844 });
  await expect(page).toHaveURL(address);
  await view.getByRole("link", { name: "진행 상황과 결과물" }).click();
  await expect(page).toHaveURL(/#\/goals\/G1$/);
  await expect(page.getByTestId("screen-goal")).toBeVisible();
});
