import { cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { HttpSource } from "../../client/src/data/http-source";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp } from "./test/helpers";

afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

const file = "#/desk/inbox/G3/contract.pdf";

test("a file links to its goal, to-do, task, run and citing page, and the run opens the same Desk file", async () => {
  const source = new SyntheticSource();
  const lookup = vi.spyOn(source, "deskLookup");
  const app = await openApp(file, { source });
  const links = within(await app.findByTestId("file-context"));
  expect((await links.findByText("client.md")).getAttribute("href")).toBe("#/desk/brain/client.md");
  expect(links.getByText("백업 주기 점검").getAttribute("href")).toBe("#/goals/G3");
  expect(links.getByText(/복구 연습에 쓸 두 시간/).getAttribute("href")).toBe("#/items/G3-ask");
  expect(links.getByText("백업: 지난 기록 살펴보기").getAttribute("href")).toBe("#/items/k-105");
  expect(within(app.getByTestId("screen-file")).getByTestId("file-state").textContent).toBe("최종본");
  expect(lookup).toHaveBeenCalledTimes(1);
  fireEvent.click(links.getByText(/실행 1/));
  const back = await app.findByRole("link", { name: "데스크에서 열기" });
  expect(back.getAttribute("href")).toBe(file);
  fireEvent.click(back);
  await waitFor(() => expect(location.hash).toBe(file));
  expect(await app.findByText("최종본")).toBeTruthy();
});

test.each([
  ["백업 주기 점검", "#/goals/G3", "screen-goal"],
  ["복구 연습에 쓸 두 시간 확인 필요", "#/items/G3-ask", "screen-item"],
  ["백업: 지난 기록 살펴보기", "#/items/k-105", "screen-item"],
  ["client.md", "#/desk/brain/client.md", "screen-file"],
])("the source opens %s", async (name, address, screen) => {
  const app = await openApp(file);
  const context = within(await app.findByTestId("file-context"));
  fireEvent.click(await context.findByRole("link", { name }));
  await waitFor(() => expect(location.hash).toBe(address));
  await app.findByTestId(screen);
  if (address.includes("brain")) await app.findByText(/Backup schedule/);
});

test("Desk search distinguishes identical paths and finds text on Brain pages", async () => {
  const app = await openApp("#/desk");
  const search = within(await app.findByTestId("desk-search"));
  const field = search.getByRole("textbox");
  const submit = (value: string) => {
    fireEvent.input(field, { target: { value } });
    fireEvent.click(search.getByRole("button", { name: "검색" }));
  };
  submit("Backup schedule");
  expect(await search.findByRole("link", { name: /^client\.md\s*기억 · brain\/client\.md/ })).toBeTruthy();
  submit("contract.pdf");
  expect((await search.findByRole("link", { name: /^contract\.pdf\s*inbox\/G3\/contract\.pdf$/ })).getAttribute("href")).toBe(file);
  fireEvent.click(search.getByRole("link", { name: /^contract\.pdf\s*home\/G3\/contract\.pdf$/ }));
  const other = await app.findByTestId("file-context");
  expect(location.hash).toBe("#/desk/home/G3/contract.pdf");
  expect(other.querySelector("a")).toBeNull();
});

test("a run resolves to its own source across repositories with identical paths", async () => {
  const source = new SyntheticSource();
  const lookup = await source.deskLookup("inbox", "G3/contract.pdf");
  if (lookup.kind !== "data") throw new Error("Missing contract");
  const [run] = lookup.data.runs;
  source.deskLookup = async (repo) => {
    const id = repo === "home" ? run : "other";
    const artifacts = lookup.data.artifacts.map((a) => ({ ...a, repo, run: id }));
    return { ...lookup, data: { ...lookup.data, repo, runs: [id], artifacts } };
  };
  const app = await openApp(`#/runs/${run}/contract.pdf`, { source });
  const original = await app.findByRole("link", { name: "데스크에서 열기" });
  expect(original.getAttribute("href")).toBe("#/desk/home/G3/contract.pdf");
});

test("draft and final marks stay with their own runs", async () => {
  const source = new SyntheticSource();
  const read = source.deskLookup.bind(source);
  source.deskLookup = async (repo, path) => {
    const result = await read(repo, path);
    if (result.kind !== "data") return result;
    const [final] = result.data.artifacts;
    result.data.artifacts.push({ ...final, run: "older", kind: "draft" });
    result.data.runs.push("older");
    return result;
  };
  const app = await openApp(file, { source });
  const context = within(await app.findByTestId("file-context"));
  const draft = context.getByText("초안").parentElement;
  const final = context.getByText("최종본").parentElement;
  expect(draft?.querySelector("a")?.getAttribute("href")).toBe("#/runs/older/contract.pdf");
  expect(final?.querySelector("a")?.textContent).toContain("실행 1");
});

test("a Brain filename or a longer reference is not a citation", async () => {
  const source = new SyntheticSource();
  source.deskSearch = async () => ({ kind: "data", at: 1, data: { hits: [
    { repo: "brain", path: "name.md", line: null, text: null },
    { repo: "brain", path: "suffix.md", line: 1, text: "inbox/G3/contract.pdf.bak" },
    { repo: "brain", path: "prefix.md", line: 2, text: "other/inbox/G3/contract.pdf" },
    { repo: "brain", path: "exact.md", line: 1, text: "[contract](inbox/G3/contract.pdf)" },
    { repo: "home", path: "other.md", line: 1, text: "inbox/G3/contract.pdf" },
  ] } });
  const app = await openApp(file, { source });
  const context = within(await app.findByTestId("file-context"));
  await context.findByText("exact.md");
  expect(context.getAllByText(/\.md$/).map((node) => node.textContent)).toEqual(["exact.md"]);
});

const reference = "inbox/G3/contract.pdf";
const atEdge = "x".repeat(199 - reference.length) + " " + reference;

function citationSource(lines: string[], status = 200) {
  const source = new SyntheticSource(), read = source.deskFile.bind(source), search = source.deskSearch.bind(source);
  const reads: string[] = [];
  source.deskSearch = async (query) => query !== reference ? search(query) : ({ kind: "data", at: 1, data: { hits: [
    ...lines.map((line, i) => ({ repo: "brain", path: "long.md", line: i + 1, text: Array.from(line).slice(0, 200).join("") })),
    { repo: "brain", path: "short.md", line: 1, text: `See (${reference})` },
    { repo: "home", path: "long.md", line: 1, text: atEdge },
  ] } });
  source.deskFile = async (repo, path) => {
    if (repo !== "brain") return read(repo, path);
    reads.push(path);
    if (status !== 200) return { ok: false, status };
    const blob = new Blob([lines.join("\n")], { type: "text/markdown" });
    return { ok: true, kind: "bytes", size: blob.size, blob };
  };
  return { source, reads };
}

test("a Brain citation after 200 characters is found with one read per page", async () => {
  const prefix = "\u{10400}".repeat(200);
  const { source, reads } = citationSource([`${prefix} other/${reference}`, `${prefix} (${reference})`]);
  const app = await openApp(file, { source });
  const context = within(await app.findByTestId("file-context"));
  await context.findByText("short.md");
  expect(context.getAllByText(/\.md$/).map((node) => node.textContent).sort()).toEqual(["long.md", "short.md"]);
  expect(reads).toEqual(["long.md"]);
});

test("a Brain citation cannot end at a clipped prefix of a longer path", async () => {
  const { source } = citationSource([`${atEdge}.bak`, `${atEdge.slice(1)}.bak`, `${"x".repeat(210)} other/${reference}`]);
  const app = await openApp(file, { source });
  const context = within(await app.findByTestId("file-context"));
  await context.findByText("short.md");
  expect(context.queryByText("long.md")).toBeNull();
});

test("a missing Brain page cannot confirm a clipped citation", async () => {
  const { source } = citationSource([atEdge], 404);
  const app = await openApp(file, { source });
  const context = within(await app.findByTestId("file-context"));
  await context.findByText("short.md");
  expect(context.queryByText("long.md")).toBeNull();
});

test.each([401, 403])("a refused Brain page clears the file context on %i", async (status) => {
  const { source } = citationSource([atEdge], status);
  const app = await openApp("#/desk", { source });
  const search = within(await app.findByTestId("desk-search"));
  fireEvent.input(search.getByRole("textbox"), { target: { value: "contract" } });
  fireEvent.click(search.getByRole("button", { name: "검색" }));
  fireEvent.click(await search.findByText(reference));
  await waitFor(() => expect(app.store.denied).toBe(true));
  expect(app.queryByTestId("file-context")).toBeNull();
});

test("editing a search and then losing access leaves no old matches", async () => {
  const source = new SyntheticSource();
  const app = await openApp("#/desk", { source });
  const search = within(await app.findByTestId("desk-search"));
  const field = search.getByRole("textbox"), submit = search.getByRole("button", { name: "검색" });
  fireEvent.input(field, { target: { value: "contract" } });
  fireEvent.click(submit);
  await search.findByText("inbox/G3/contract.pdf");
  fireEvent.input(field, { target: { value: "terms" } });
  expect(search.queryAllByRole("link")).toHaveLength(0);
  source.deskSearch = async () => ({ kind: "failed", denied: true, offline: false, at: 1 });
  fireEvent.click(submit);
  await waitFor(() => expect(app.store.denied).toBe(true));
  expect(search.queryAllByRole("link")).toHaveLength(0);
});

test("a refused file read cannot load its work or memory", async () => {
  const source = new SyntheticSource();
  const app = await openApp("#/desk", { source });
  const box = within(await app.findByTestId("desk-search"));
  fireEvent.input(box.getByRole("textbox"), { target: { value: "contract.pdf" } });
  fireEvent.click(box.getByRole("button", { name: "검색" }));
  const link = await box.findByRole("link", { name: /^contract\.pdf\s*inbox\/G3\/contract\.pdf$/ });
  source.deskFile = async () => ({ ok: false, status: 403 });
  const lookup = vi.spyOn(source, "deskLookup"), search = vi.spyOn(source, "deskSearch");
  fireEvent.click(link);
  await waitFor(() => expect(app.store.denied).toBe(true));
  expect(app.queryByTestId("file-context")).toBeNull();
  expect(lookup).not.toHaveBeenCalled();
  expect(search).not.toHaveBeenCalled();
});

test("search sends the current login and encodes the whole query", async () => {
  const urls: string[] = [];
  const source = new HttpSource("web", { token: () => "synthetic-login", fetch: async (url, options) => {
    expect(new Headers(options?.headers).get("X-Lina-Token")).toBe("synthetic-login");
    urls.push(String(url));
    return new Response(null, { status: 403 });
  } });
  expect(await source.deskSearch("A&B + C")).toMatchObject({ kind: "failed", denied: true });
  expect(urls).toEqual(["/api/lina/desk/search?q=A%26B+%2B+C"]);
});


test("only a matching committed version links a source, and opening it rechecks the grant", async () => {
  const source = new SyntheticSource();
  const lookup = await source.deskLookup("inbox", "G3/contract.pdf");
  if (lookup.kind !== "data") throw new Error("Missing fixture");
  const [artifact] = lookup.data.artifacts;
  const result = { ...artifact, commit: "CA1", version: "VA1", evidence: "sent" as const };
  const origin = { file: { repo: "inbox", path: "private/news.txt" }, version: "S1", commit: "CS1" };
  source.deskLookup = async () => ({ ...lookup, data: { ...lookup.data, artifacts: [result, { ...artifact, run: "staged", commit: null }] } });
  source.goalSources = async (goal, instruction) => ({ kind: "data", at: 1, data: { goal, sources: [
    { instruction: "I", ...(instruction ? {} : { origin }), files: [result, { ...result, version: "VA2", commit: "CA2", evidence: "cited" }] },
  ] } });
  const app = await openApp(file, { source });
  const links = within(await app.findByTestId("file-context"));
  expect(await links.findByText(/CA1.*VA1/)).toBeTruthy();
  expect(links.getByText("워커에게 전달")).toBeTruthy();
  expect(links.queryByText(/CA2|VA2|워커가 인용|private/)).toBeNull();
  expect(links.getAllByRole("link").some((a) => a.getAttribute("href")?.includes("staged"))).toBe(false);
  fireEvent.click(links.getByRole("button", { name: /출처 열기/ }));
  expect(await links.findByText("출처를 열 수 없음")).toBeTruthy();
  expect(links.queryByText(/private|S1/)).toBeNull();
});

test("a Desk search with no match offers one button that empties the query and refocuses the field; a failed one offers none", async () => {
  const source = new SyntheticSource();
  const app = await openApp("#/desk", { source });
  const search = within(await app.findByTestId("desk-search"));
  const field = search.getByRole("textbox"), submit = search.getByRole("button", { name: "검색" });
  source.deskSearch = async () => ({ kind: "failed", denied: false, offline: false, at: 1 });
  fireEvent.input(field, { target: { value: "zzfail" } });
  fireEvent.click(submit);
  await search.findByText("읽기 실패");
  expect(search.queryByRole("button", { name: "검색어 지우기" })).toBeNull();

  source.deskSearch = async () => ({ kind: "data", at: 1, data: { hits: [] } });
  fireEvent.click(submit);
  fireEvent.click(await search.findByRole("button", { name: "검색어 지우기" }));
  expect((field as HTMLInputElement).value).toBe("");
  expect(document.activeElement).toBe(field);
  expect(search.queryByText("결과 없음")).toBeNull();
});

test("a file's linked work that cannot be read names a lost connection and is read again on request", async () => {
  const source = new SyntheticSource(), read = source.deskLookup.bind(source);
  source.deskLookup = async () => ({ kind: "failed", denied: false, offline: true, at: 1 });
  const app = await openApp("#/desk/inbox/G3/contract.pdf", { source }), file = within(await app.findByTestId("screen-file"));
  const line = await file.findByText(/연결 끊김/);
  source.deskLookup = read;
  fireEvent.click(within(line).getByRole("button", { name: "다시 시도" }));
  await file.findByTestId("file-context");
  expect(file.queryByText(/연결 끊김/)).toBeNull();
});

test.each([["read", undefined], ["refused", { kind: "failed", denied: true, offline: false, at: 1 }]] as const)("a retry whose line goes keeps the focus in a file without versions (%s)", async (_, then) => {
  const source = new SyntheticSource({ deskVersions: false }), read = source.deskLookup.bind(source);
  source.deskLookup = async () => ({ kind: "failed", denied: false, offline: false, at: 1 });
  const app = await openApp("#/desk/inbox/G3/contract.pdf", { source }), panel = await app.findByTestId("screen-file");
  const press = within(await within(panel).findByText(/읽기 실패: 작업/)).getByRole("button", { name: "다시 시도" });
  source.deskLookup = then ? async () => then : read;
  press.focus();
  fireEvent.click(press);
  await waitFor(() => expect(within(panel).queryByText(/읽기 실패: 작업|불러오는 중 다시 시도/)).toBeNull());
  await waitFor(() => expect(document.activeElement).toBe(panel));
});
