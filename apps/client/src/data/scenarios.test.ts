import { expect, test, vi } from "vitest";
import type { OfficialScenario } from "../api/client";
import { HttpSource } from "./http-source";

const words = (ko: string) => ({ ko, en: `${ko} (en)` });
const compare: OfficialScenario = {
  id: "compare-notes", version: 1, category: "work", name: words("메모 비교"), summary: words("두 메모를 비교합니다."),
  search_words: { ko: ["메모"], en: ["notes"] },
  inputs: [{ key: "first", type: "document", label: words("첫 메모"), required: true, accepts: ["pasted_text"] }],
  playbook: { how: "review", what: "document" }, kits: [], connections: [],
  effects: { reads: ["given_documents"], changes_source: false, writes: [], delivers: false, charges: false },
  modes: ["once"], availability: { status: "runnable" },
  steps: [{ by: "lina", text: words("다른 줄을 찾습니다.") }],
  result: { synthetic: true, text: words("둘째 줄이 다름") }, handoff: { text: words("고르는 일은 직접 합니다.") },
};
const release = { release: "1.2.3", digest: "0".repeat(64) };
const answering = (status: number, body: unknown) => {
  const fetch = vi.fn(async () => new Response(JSON.stringify(body), { status }));
  return { fetch, source: new HttpSource("web", { fetch, token: () => "test" }) };
};

test("the released list and detail reach the screens in Korean and name no agent", async () => {
  const list = answering(200, { ...release, scenarios: [compare] });
  const summary = { id: "compare-notes", name: "메모 비교", mine: false, inputs: ["첫 메모"] };
  expect(await list.source.readScenarios()).toEqual({ kind: "data", data: [summary] });
  expect(list.fetch).toHaveBeenCalledWith("/api/lina/scenarios", expect.anything());

  const detail = answering(200, { ...release, scenario: compare });
  expect(await detail.source.readScenario("compare-notes")).toEqual({ kind: "data", data: {
    ...summary, description: "두 메모를 비교합니다.", example: "둘째 줄이 다름", steps: ["다른 줄을 찾습니다."], agent: null, reason: null,
  } });
  expect(detail.fetch).toHaveBeenCalledWith("/api/lina/scenarios/compare-notes", expect.anything());
});

test("an example that cannot be run says why in its description", async () => {
  const availability = { status: "example_only" as const, reason: words("아직 예시만 볼 수 있습니다.") };
  const read = await answering(200, { ...release, scenario: { ...compare, availability } }).source.readScenario("compare-notes");
  expect(read).toMatchObject({ kind: "data", data: { description: "두 메모를 비교합니다. 아직 예시만 볼 수 있습니다." } });
});

test("a retired id, an unknown id and a failed read are told apart", async () => {
  const kind = async (status: number) => (await answering(status, {}).source.readScenario("a/b")).kind;
  expect([await kind(410), await kind(404), await kind(500)]).toEqual(["retired", "missing", "failed"]);
  expect(await answering(500, {}).source.readScenarios()).toEqual({ kind: "failed" });
});
