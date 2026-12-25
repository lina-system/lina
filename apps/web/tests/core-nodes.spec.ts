import { spawn, type ChildProcess } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { expect, test, type Page, type Response, type TestInfo } from "@playwright/test";
import { coreEnv, coreShot, runSql, withToken } from "./helpers";

// The owner's node actions of the Nodes screen and a node's page, on a real core and a real lina-node (lina#1019).
// The run needs, besides the token and the store the other core specs take:
//   LINA_NODE_BIN           the lina-node binary, started for real with `join <origin> <code> --folder <tmp>`
//   LINA_OWNER_DEVICE_FILE  a file holding the device name the core's tailscale stand-in answers for whois; the core
//                           was started with that device as the owner's, so writing another name makes it refuse
//   LINA_KEEPERS            two agent ids, "first,second"; the person's agent is the first and joins keep it
const { token, store } = coreEnv();
const [nodeBin, deviceFile, keepers] = [process.env.LINA_NODE_BIN, process.env.LINA_OWNER_DEVICE_FILE, (process.env.LINA_KEEPERS ?? "").split(",").filter(Boolean)];
const [FIRST, SECOND] = keepers;
const STRANGER = "stranger";
// Joined names stay taken in the store, so each run names its nodes afresh.
const RUN = Date.now().toString(36);

test.use({ serviceWorkers: "block" });
test.describe.configure({ mode: "serial" });
test.skip(!token || !store || !nodeBin || !deviceFile || keepers.length !== 2, "needs a local core with owner devices, lina-node and two agents (LINA_APP_TOKEN, LINA_STORE, LINA_NODE_BIN, LINA_OWNER_DEVICE_FILE, LINA_KEEPERS)");

const sql = (text: string) => text.replaceAll("'", "''");
const hashOf = (name: string) => `#/settings/device/${encodeURIComponent(name)}`;
const activeRow = (name: string, column: string) => runSql(store!, `SELECT ${column} FROM public.nodes WHERE name = '${sql(name)}' AND removed_at IS NULL`);

interface Joined { name: string; folder: string; process: ChildProcess; }
const running: ChildProcess[] = [];
const folders: string[] = [];
const ownerDevice = () => readFileSync(deviceFile!, "utf8");

test.afterEach(() => {
  for (const child of running.splice(0)) child.kill("SIGKILL");
  for (const folder of folders.splice(0)) rmSync(folder, { recursive: true, force: true });
});

const call = (page: Page, method: string, tail: string) =>
  page.waitForResponse((res) => res.request().method() === method && decodeURIComponent(new URL(res.url()).pathname) === `/api/lina${tail}`);

async function expectAnswer(answered: Promise<Response>, status: number, code?: string): Promise<void> {
  const res = await answered;
  expect([res.status(), code ? (await res.json()).error.code : undefined]).toEqual([status, code]);
}

const stateToken = (folder: string): string => JSON.parse(readFileSync(join(folder, "state.json"), "utf8")).token;
// The token is checked before the body is read, so an empty poll body separates a live token (422) from a dead one (401).
const pollAs = async (page: Page, bearer: string) => (await page.request.post("/api/lina/node/poll", { headers: { Authorization: `Bearer ${bearer}` }, data: {} })).status();
const accepted = async (page: Page, bearer: string) => (await pollAs(page, bearer)) === 422;

// lina-node join keeps polling after it joins, so it runs in the background until the test kills it.
function joinFrom(command: string, folder: string): ChildProcess {
  const match = /^lina-node join (\S+) (\S+)$/.exec(command.trim());
  expect(match, `join command ${command}`).not.toBeNull();
  const child = spawn(nodeBin!, ["join", match![1], match![2], "--folder", folder], { stdio: "ignore", env: { ...process.env, HOME: folder } });
  running.push(child);
  return child;
}

const nodeSheet = (page: Page) => page.getByTestId("node-sheet");
const actionSheet = (page: Page) => page.getByTestId("node-action-sheet");
const shot = (page: Page, info: TestInfo, state: string) => coreShot(page, info, `nodes-${state}-${page.viewportSize()?.width}.png`);

async function invite(page: Page, name: string): Promise<string> {
  await page.getByTestId("node-join").click();
  if (page.viewportSize()!.width <= 900) await expect(nodeSheet(page)).toHaveAttribute("data-frame", "page");
  else await expect(nodeSheet(page)).toHaveAttribute("role", "dialog");
  await nodeSheet(page).getByRole("textbox", { name: "노드 이름" }).fill(name);
  const answered = call(page, "POST", "/nodes/invites");
  await page.getByTestId("node-invite").click();
  await expectAnswer(answered, 200);
  await expect(nodeSheet(page)).toHaveAttribute("data-step", "invited");
  return (await page.getByTestId("node-command").innerText()).trim();
}

async function inviteAndJoin(page: Page, info: TestInfo, suffix: string): Promise<Joined> {
  const name = `${info.project.name}${suffix}${RUN}`;
  const folder = mkdtempSync(join(tmpdir(), "linanodespec"));
  folders.push(folder);
  await withToken(page, token, "/app/#/nodes");
  const command = await invite(page, name);
  expect(command).toMatch(/^lina-node join https?:\/\/\S+ \S+$/);
  expect(activeRow(name, "keeper")).toBe(FIRST);
  await shot(page, info, `${suffix}-invited`);
  const process = joinFrom(command, folder);
  await expect(nodeSheet(page)).toHaveAttribute("data-step", "joined", { timeout: 90_000 });
  await shot(page, info, `${suffix}-joined`);
  await page.getByTestId("node-close").click();
  return { name, folder, process };
}

async function openDevice(page: Page, name: string): Promise<void> {
  const row = page.getByTestId("node-row").filter({ hasText: name });
  await expect(row.locator("a").first()).toHaveAttribute("href", hashOf(name));
  await row.locator("a").first().click();
  await expect.poll(() => page.evaluate(() => location.hash)).toBe(hashOf(name));
  await expect(page.getByTestId("node-name")).toContainText(name);
}

async function startAction(page: Page, trigger: string, step: string): Promise<void> {
  await page.getByTestId(trigger).click();
  const sheet = actionSheet(page);
  if (page.viewportSize()!.width <= 900) await expect(sheet).toHaveAttribute("data-frame", "page");
  else await expect(sheet).toHaveAttribute("role", "dialog");
  await expect(sheet).toHaveAttribute("data-step", step);
}

async function rename(page: Page, from: string, to: string): Promise<Response> {
  await startAction(page, "node-rename", "rename");
  const field = actionSheet(page).getByRole("textbox", { name: "노드 이름" });
  await expect(field).toHaveValue(from);
  await field.fill(to);
  const answered = call(page, "PATCH", `/nodes/${from}`);
  await page.getByTestId("node-save").click();
  return answered;
}

async function confirmTyped(page: Page, name: string, word: string): Promise<void> {
  await expect(page.getByTestId("node-confirm-text")).toHaveText(`${name} · ${word}`);
  const confirm = page.getByTestId("node-confirm");
  await expect(confirm).toBeDisabled();
  await actionSheet(page).getByRole("textbox", { name: "노드 이름" }).fill(name);
  await expect(confirm).toBeEnabled();
}

test("an invited node joins for real and the join form follows it to joined", async ({ page }, info) => {
  test.setTimeout(150_000);
  const { name } = await inviteAndJoin(page, info, "join");
  await expect(page.getByTestId("node-row").filter({ hasText: name })).toHaveCount(1);
  expect(activeRow(name, "token_sha256 IS NOT NULL")).toBe("t");
  await shot(page, info, "list");
});

test("replacing the token ends the old one and the new code brings the same node back", async ({ page }, info) => {
  test.setTimeout(180_000);
  const node = await inviteAndJoin(page, info, "renew");
  const [id, oldToken] = [activeRow(node.name, "node_id"), stateToken(node.folder)];
  expect(await accepted(page, oldToken)).toBe(true);
  await openDevice(page, node.name);
  await shot(page, info, "device");

  await startAction(page, "node-renew", "renew");
  await confirmTyped(page, node.name, "토큰 교체");
  await shot(page, info, "renew-confirm");
  const answered = call(page, "POST", `/nodes/${node.name}/remove`);
  await page.getByTestId("node-confirm").click();
  await expectAnswer(answered, 200);
  await expect(nodeSheet(page)).toHaveAttribute("data-step", "invited");
  expect(await pollAs(page, oldToken)).toBe(401);
  node.process.kill("SIGKILL");
  await shot(page, info, "renew-invited");

  const command = (await page.getByTestId("node-command").innerText()).trim();
  const folder = mkdtempSync(join(tmpdir(), "linanodespec"));
  folders.push(folder);
  joinFrom(command, folder);
  await expect(nodeSheet(page)).toHaveAttribute("data-step", "joined", { timeout: 90_000 });
  await shot(page, info, "renew-joined");
  expect([activeRow(node.name, "node_id"), activeRow(node.name, "keeper")]).toEqual([id, FIRST]);
  expect(await accepted(page, stateToken(folder))).toBe(true);
  expect(await pollAs(page, oldToken)).toBe(401);
});

test("the name and the keeper change from the node's page", async ({ page }, info) => {
  test.setTimeout(150_000);
  const node = await inviteAndJoin(page, info, "edit");
  const [id, renamed] = [activeRow(node.name, "node_id"), `${node.name}next`];
  await openDevice(page, node.name);
  await startAction(page, "node-rename", "rename");
  await shot(page, info, "rename");
  await page.getByTestId("node-close").click();

  await expectAnswer(rename(page, node.name, renamed), 200);
  await expect.poll(() => page.evaluate(() => location.hash)).toBe(hashOf(renamed));
  await expect(page.getByTestId("node-name")).toContainText(renamed);
  expect([activeRow(renamed, "node_id"), activeRow(node.name, "node_id")]).toEqual([id, ""]);
  await shot(page, info, "renamed");

  await startAction(page, "node-keeper-edit", "keeper");
  await shot(page, info, "keeper");
  // On a short screen the form stays inside it and every agent can still be scrolled to and chosen.
  const size = page.viewportSize()!;
  await page.setViewportSize({ width: size.width, height: 160 });
  if (size.width <= 900) await expect(actionSheet(page)).toHaveAttribute("data-frame", "page");
  const box = (await actionSheet(page).boundingBox())!;
  expect([box.y >= 0, box.y + box.height <= 160]).toEqual([true, true]);
  for (const radio of await actionSheet(page).getByRole("radio").all()) { await radio.scrollIntoViewIfNeeded(); await expect(radio).toBeInViewport(); }
  await expect(page.getByTestId("node-close")).toBeInViewport();
  await shot(page, info, "keeper-short");
  await page.setViewportSize(size);
  const answered = call(page, "PATCH", `/nodes/${renamed}`);
  const agents = (await (await page.request.get("/api/lina/agents", { headers: { "X-Lina-Token": token! } })).json()) as { agents: { id: string; name: string }[] };
  const second = agents.agents.find((a) => a.id === SECOND)!.name;
  await actionSheet(page).getByRole("radio", { name: second, exact: true }).click();
  await expectAnswer(answered, 200);
  expect(activeRow(renamed, "keeper")).toBe(SECOND);
  await expect(page.getByTestId("node-keeper")).toContainText(second);
  await shot(page, info, "keeper-changed");
});

test("removing a node drops its row and its token, and the same name can be invited again", async ({ page }, info) => {
  test.setTimeout(180_000);
  const node = await inviteAndJoin(page, info, "gone");
  const oldToken = stateToken(node.folder);
  await openDevice(page, node.name);
  await startAction(page, "node-remove", "remove");
  await confirmTyped(page, node.name, "노드 제거");
  await shot(page, info, "remove-confirm");
  const answered = call(page, "POST", `/nodes/${node.name}/remove`);
  await page.getByTestId("node-confirm").click();
  await expectAnswer(answered, 200);
  await expect.poll(() => page.evaluate(() => location.hash)).toBe("#/nodes");
  await expect(page.getByTestId("node-row").filter({ hasText: node.name })).toHaveCount(0);
  expect(runSql(store!, `SELECT count(*) FROM public.nodes WHERE name = '${sql(node.name)}' AND removed_at IS NOT NULL`)).toBe("1");
  expect(await pollAs(page, oldToken)).toBe(401);
  await shot(page, info, "removed");

  await invite(page, node.name);
  expect(activeRow(node.name, "token_sha256 IS NULL")).toBe("t");
  await shot(page, info, "reinvited");
});

test("a refused change says why in the form: 400, 409, 403 and 404", async ({ page }, info) => {
  test.setTimeout(240_000);
  const node = await inviteAndJoin(page, info, "refused");
  const held = `${node.name}held`;
  await invite(page, held);
  await page.getByTestId("node-close").click();
  await openDevice(page, node.name);
  const alert = page.getByTestId("write-error");
  const refused = async (to: string, status: number, code: string, words: string, state: string) => {
    await expectAnswer(rename(page, node.name, to), status, code);
    await expect(alert).toHaveText(words);
    await shot(page, info, state);
    await page.getByTestId("node-close").click();
    await expect(actionSheet(page)).toHaveCount(0);
  };

  await refused("x".repeat(65), 400, "invalid_name", "이름이 올바르지 않음", "error-400");
  await refused(held, 409, "node_exists", "이미 있는 이름", "error-409");

  const owner = ownerDevice();
  writeFileSync(deviceFile!, STRANGER);
  try {
    await refused(`${node.name}other`, 403, "not_owner_device", "이 기기에서는 보기만 가능", "error-403");
  } finally {
    writeFileSync(deviceFile!, owner);
  }

  // The row goes away behind the open page without an event, so the page still shows it and the save finds nothing.
  runSql(store!, `UPDATE public.nodes SET removed_at = now(), token_sha256 = NULL WHERE name = '${sql(node.name)}' AND removed_at IS NULL`);
  await refused(`${node.name}other`, 404, "node_not_found", "찾을 수 없음", "error-404");
});
