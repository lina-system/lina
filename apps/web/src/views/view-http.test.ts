// @vitest-environment node
// The app's calls to #26's routes, as contracts/openapi/goals.yaml writes them: the paths, the edit body, and each answer read
// into what the screen does (saved, conflict with the current data, refused, a value the field does not take).
import { describe, expect, test } from "vitest";
import { HttpSource } from "../../../client/src/data/http-source";

const answer = (status: number, body: unknown) => new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json" } });
function source(reply: (url: string, init?: RequestInit) => Response) {
  const calls: { url: string; init?: RequestInit }[] = [];
  const http = new HttpSource("web", { fetch: (async (url: string, init?: RequestInit) => { calls.push({ url, init }); return reply(url, init); }) as typeof fetch, token: () => "t" });
  return { http, calls };
}
const EDIT = { id: "view_3f9a1c20b7de", source: "pick", base: "v1:77a0", request_id: "6f1d2c3a-0000-4000-8000-000000000028", change: { set: { record: "one", values: { chosen: "f_a1" } } } };

describe("views over HTTP", () => {
  test("open and list read the routes by id, and an edit posts the body as it is", async () => {
    const { http, calls } = source((url) => (url.includes("/desk/views") ? answer(200, { views: [] }) : url.includes("/desk/view/edit") ? answer(200, { version: "v1:8c15", record: { id: "one", chosen: "f_a1" } }) : answer(404, { error: { code: "unknown_view", message: "x" } })));
    expect(await http.views()).toEqual({ ok: true, views: [] });
    expect(await http.openView("view_3f9a1c20b7de")).toEqual({ ok: false, code: "unknown_view" });
    expect(await http.editView(EDIT)).toEqual({ ok: true, version: "v1:8c15", record: { id: "one", chosen: "f_a1" } });
    expect(calls.map((c) => `${c.init?.method ?? "GET"} ${c.url}`)).toEqual(["GET /api/lina/desk/views", "GET /api/lina/desk/view?id=view_3f9a1c20b7de", "POST /api/lina/desk/view/edit"]);
    expect(JSON.parse(String(calls[2].init?.body))).toEqual(EDIT);
  });

  test("a read that was lost is told apart from a view the core cannot read", async () => {
    const cut = () => new Response(new ReadableStream({ start: (body) => body.error(new TypeError("terminated")) }), { status: 200, headers: { "Content-Type": "application/json" } });
    const code = async (reply: () => Response) => { const r = await source(reply).http.openView(EDIT.id); return r.ok ? "ok" : r.code; };
    expect(await code(() => { throw new TypeError("offline"); })).toBe("failed");
    expect(await code(cut)).toBe("failed");
    expect(await code(() => answer(502, { error: { code: "forge_error", message: "x" } }))).toBe("failed");
    expect(await code(() => answer(400, { error: { code: "invalid_edit", message: "x" } }))).toBe("unreadable");
    expect(await code(() => answer(422, { error: { code: "unsupported", message: "x" } }))).toBe("unreadable");
    // A refused token says nothing about the person's access to the view, so what was typed stays.
    expect(await code(() => answer(401, { error: { code: "unauthorized", message: "x" } }))).toBe("token_refused");
    expect(await code(() => answer(403, { error: { code: "not_allowed", message: "x" } }))).toBe("not_allowed");
    // Of the 404s, only the core's own word that there is no such view may clear what was typed.
    expect(await code(() => new Response("<h1>Not found</h1>", { status: 404 }))).toBe("failed");
  });

  test("each refusal is read apart, and a conflict carries the current data", async () => {
    const replies: Response[] = [
      answer(409, { error: { code: "conflict", message: "x" }, source: "pick", current: { version: "v1:e002", records: [{ id: "one", chosen: "f_c3" }] }, attempted: EDIT.change }),
      answer(409, { error: { code: "source_missing", message: "x" }, source: "pick" }),
      answer(403, { error: { code: "not_allowed", message: "x" }, source: "pick" }),
      answer(403, { error: { code: "not_owner_device", message: "x" } }),
      answer(422, { error: { code: "unsupported", message: "x" } }),
      answer(400, { error: { code: "invalid_edit", message: "x" } }),
      answer(502, { error: { code: "forge_error", message: "x" } }),
      answer(401, { error: { code: "unauthorized", message: "x" } }),
    ];
    const { http } = source(() => replies.shift()!);
    const got = [];
    for (let i = 0; i < 8; i += 1) got.push(await http.editView(EDIT));
    expect(got).toEqual([
      { ok: false, code: "conflict", source: "pick", current: { version: "v1:e002", records: [{ id: "one", chosen: "f_c3" }] } },
      { ok: false, code: "source_missing", source: "pick" },
      { ok: false, code: "not_allowed", source: "pick" },
      { ok: false, code: "not_allowed" },
      { ok: false, code: "unsupported" },
      { ok: false, code: "invalid_edit" },
      { ok: false, code: "failed" },
      { ok: false, code: "token_refused" },
    ]);
    const lost = source(() => { throw new Error("offline"); });
    expect(await lost.http.editView(EDIT)).toEqual({ ok: false, code: "failed" });
  });
});
