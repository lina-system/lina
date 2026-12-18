import { expect, test } from "@playwright/test";
import { agentTalkPath, sentMessageId, talkPath, talkText, type AgentTalkHistory, type TalkRequest } from "../src/api/client";
import { coreEnv, LIST_ROUTES, runSql, serveCore, withToken } from "./helpers";

test.use({ serviceWorkers: "block" });

// The core-talk lane runs these against the disposable core with safe-retry.mock.json.
// The regular capture matrix serves the same HTTP boundary with fixture data.
for (const [status, retry] of [[504, false], [504, true], [502, true]] as const) {
  test(`a goal message that lost its answer (${status}) settles once ${retry ? "with retry" : "from history"}`, async ({ page }, info) => {
    const { store, token } = coreEnv();
    const agent = store ? "mock" : "ag-1", title = store ? `Review ${status} ${retry}` : "릴리스 노트 정리";
    const goal = store ? runSql(store, `
      WITH c AS (
        INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
        VALUES (gen_random_uuid(), 'mock', 'goal', 'Test') RETURNING conversation_id
      )
      INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction)
      SELECT gen_random_uuid(), 'mock', conversation_id, '${title}', 'Review notes' FROM c RETURNING goal_id`) : "G1";
    const posts: TalkRequest[] = [], messages: AgentTalkHistory["messages"] = [];
    const words = `검토해 주세요 ${status} ${retry}`;
    let release = () => {};
    const held = new Promise<void>(resolve => { release = resolve; });
    if (store) await withToken(page, token);
    else await serveCore(page, { routes: [...LIST_ROUTES, ["item", goal]] });
    await page.route(`**${agentTalkPath(agent)}`, async route => {
      expect(route.request().method()).toBe("GET");
      if (posts.length) await held;
      if (store) return route.continue();
      await route.fulfill({ json: { agent, session_id: "app-ag-1", messages } });
    });
    await page.route(`**${talkPath(goal)}`, async route => {
      const body: TalkRequest = route.request().postDataJSON();
      posts.push(body);
      if (posts.length === 1 && status === 502) return route.fulfill({ status });
      const response = store ? await route.fetch() : undefined;
      if (response) expect(response.ok()).toBe(true);
      else if (body.id) {
        const id = sentMessageId(agent, body.id);
        if (!messages.some(m => m.id === id)) messages.push({
          id, role: "user", content: talkText(body), timestamp: Date.now() / 1000, ref: { kind: "item", id: goal }, to_goal: true,
        });
      }
      if (posts.length === 1) return route.fulfill({ status });
      if (response) return route.fulfill({ response });
      await route.fulfill({ contentType: "text/event-stream", body: "event: done\ndata: {}\n\n" });
    });

    await page.goto(`/app/#/talk/${agent}`);
    const chat = page.getByTestId("agent-talk"), field = chat.getByRole("textbox", { name: "메시지" });
    await expect(chat.getByTestId("talk-loading")).toHaveCount(0);
    await chat.getByTestId("choose-goal").click();
    await chat.getByTestId("goal-options").getByText(title, { exact: true }).click();
    await field.fill(words);
    await chat.getByRole("button", { name: "보내기", exact: true }).click();
    const line = chat.getByTestId("talk-mine").filter({ hasText: words });
    const again = line.getByTestId("talk-resend");
    await expect(again).toBeVisible();
    await expect(field).toHaveValue("");
    await page.screenshot({ path: `captures/goal-${status}-${retry}-${info.project.name}.png` });
    if (retry) {
      const accepted = page.waitForResponse(res => new URL(res.url()).pathname === talkPath(goal) && res.ok());
      await again.click();
      await accepted;
      expect(posts).toHaveLength(2);
      expect(posts[1]).toEqual(posts[0]);
    }
    const read = page.waitForResponse(res => new URL(res.url()).pathname === agentTalkPath(agent) && res.ok());
    release();
    const history: AgentTalkHistory = await (await read).json();
    const first = posts[0];
    expect(first.expected_agent).toBe(agent);
    expect(first.parts).toEqual([{ type: "text", text: words }]);
    if (!first.id) throw new Error("Missing goal message id");
    expect(history.messages.filter(m => m.role === "user" && (m.text ?? m.content) === words).map(m => m.id))
      .toEqual([sentMessageId(agent, first.id)]);
    if (store) expect(runSql(store, `
      SELECT count(*) FROM talk.messages m JOIN goals.goals g ON m.conversation_id = g.conversation_id::text
      WHERE g.goal_id = '${goal}' AND m.role = 'user' AND m.speaker = 'owner' AND strpos(m.content, '${words}') > 0`)).toBe("1");
    await expect(again).toHaveCount(0);
    await expect(line).toHaveCount(1);
    await expect(line.getByTestId("talk-to-goal")).toContainText(title);
    expect(posts).toHaveLength(retry ? 2 : 1);
  });
}
