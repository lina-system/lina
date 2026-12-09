import { render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import type { TodoItem } from "./api/client";
import { App } from "./app";
import { Store } from "./data/store";
import { SyntheticSource } from "./data/synthetic-source";

// lina#278: an approval's to-do carries what it asks the yes for; the app words its card from that, never the summary.

type Approval = NonNullable<TodoItem["todo"]["approval"]>;
const VALUE = "pw-7Hq2-never-drawn";
const COMMAND = "find . -maxdepth 1 -name no-such-file -delete; echo approved-run";
const DELETE: Approval = { code: "secret_delete", target: "mail", data: { title: "mail", vault: "test-vault" } };
const FIND: Approval = { code: "find_delete", target: COMMAND };
const OVER_SSH = "ssh build-host 'rm -rf ~/work/tmp/x'";
const LASTING: Approval = { code: "recursive_delete", target: OVER_SSH, data: { host: "build-host", lasts: "conversation", codes: ["recursive_delete"] } };
const OVER_SSH_BOTH = "ssh build-host 'rm -rf ~/work/tmp/x && systemctl restart web'";
const BOTH: Approval = { code: "recursive_delete", target: OVER_SSH_BOTH, data: { host: "build-host", lasts: "conversation", codes: ["recursive_delete", "system_service"] } };
const SHARE: Approval = { code: "secret_share", target: "mail", data: { title: "mail", vault: "test-vault", addresses: ["mira.ops"], expires_in: 604_800, once: true } };

function todo(id: string, title: string, approval: Approval): TodoItem {
  return {
    id, kind: "todo", title, state: "not_started", detail: [], since: 0, line: "", agent: "ag-1", doer: null, on_person: true,
    goal_id: null, task_id: null, conversation_id: null, due: null,
    todo: { answer: null, answered_by: null, answer_source: null, note: null, opened_by: "agent", judgement: true, endable: false, material: "", options: ["approve", "reject"], reason: "", recommend: "", approval },
  };
}

/** The chat of the first agent, with a message that holds the to-do's card. */
async function openCard(row: TodoItem) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: true, media: query, addEventListener() {}, removeEventListener() {} }));
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
  source.scene.rows.push(row);
  vi.spyOn(source, "agentTalkHistory").mockResolvedValue({ kind: "data", data: { agent: "ag-1", session_id: "s", messages: [{ id: "m1", role: "assistant", content: "", timestamp: 1, ref: { kind: "item", id: row.id } }] }, at: 1 });
  window.history.replaceState(null, "", "/app/#/talk/ag-1");
  const view = render(<App store={new Store(source)} />);
  const card = await waitFor(() => within(view.getByTestId("agent-talk")).getByTestId("item-card"));
  return { source, card };
}

const tiles = (card: HTMLElement) => [...card.querySelectorAll(".item-card-tile")].map((tile) => tile.textContent);

afterEach(() => {
  vi.unstubAllGlobals();
  document.body.innerHTML = "";
});

test.each([
  ["a secret delete", todo("ap-del", "secret_delete", DELETE), "비밀 정보 삭제", "mail", / · test-vault$/],
  ["a secret share", todo("ap-share", "secret_share", SHARE), "비밀 정보 공유", "mail", / · test-vault · mira\.ops · 7일 유효 · 한 번만 열림$/],
  ["a dangerous command", todo("ap-find", "find -delete", FIND), "찾은 파일 삭제", COMMAND, /^[^·]+$/],
  // lina#428: a yes covers the same kind of command on that machine for the rest of the conversation.
  ["a command over ssh", todo("ap-ssh", "recursive delete", LASTING), "폴더째 삭제", OVER_SSH, / · build-host · 이 대화 동안$/],
  ["a command over ssh that two rules ask about", todo("ap-ssh2", "recursive delete", BOTH), "폴더째 삭제", OVER_SSH_BOTH, / · 서비스 중지 · build-host · 이 대화 동안$/],
])("%s's to-do card reads in words, and a tap sends the code", async (_name, row, label, line, status) => {
  const { source, card } = await openCard(row);
  const answer = vi.spyOn(source, "answer");
  expect(card.querySelector(".item-card-title")?.textContent).toBe(label);
  expect(card.querySelector(".item-card-command")?.textContent).toBe(line);
  expect(card.querySelector(".item-card-status")?.textContent).toMatch(status);
  expect(tiles(card)).toEqual(["거절", "승인"]);
  expect(card.querySelector(".is-recommended")).toBeNull();
  for (const raw of ["secret_delete", "secret_share", "approve", "reject", "find -delete"]) {
    // The command itself holds "approved-run".
    expect(card.textContent?.replaceAll(COMMAND, "")).not.toContain(raw);
  }
  (card.querySelectorAll(".item-card-tile")[1] as HTMLButtonElement).click();
  await waitFor(() => expect(card.classList.contains("is-folded")).toBe(true));
  expect(card.getAttribute("aria-label")).toBe(`${label} · 승인`);
  await waitFor(() => expect(answer).toHaveBeenCalledWith(row.id, { option: "approve" }), { timeout: 10_000 });
}, 15_000);

test("no field's value is drawn, even when the data carries one", async () => {
  const { card } = await openCard(todo("ap-del", "secret_delete", { ...DELETE, data: { ...DELETE.data, value: VALUE, password: VALUE } }));
  expect(card.querySelector(".item-card-command")?.textContent).toBe("mail");
  expect(card.textContent).not.toContain(VALUE);
});
