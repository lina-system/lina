// @vitest-environment node
// The owner's allowances of chosen files to one agent (#26 v0.7, proposed): what is reported is what the core holds
// after the calls, file by file, and nothing beyond the chosen files and agent is written.
import { describe, expect, test } from "vitest";
import { SyntheticAccess } from "../data/synthetic-access";
import { applyAccess, summary } from "./access-model";

const A = { repo: "inbox", path: "views/v/data/items.json" }, B = { repo: "inbox", path: "views/v/data/notes.json" }, C = { repo: "inbox", path: "g/mix-a.wav" };
const OTHER = { repo: "inbox", path: "elsewhere/plan.md" };
const start = () => new SyntheticAccess([A, B, C, OTHER], [
  { file: A, agent: "gamma", can: "read", by: "owner", granted_at: 1 },
  { file: OTHER, agent: "beta", can: "edit", by: "owner", granted_at: 2 },
]);
const kinds = (r: Awaited<ReturnType<typeof applyAccess>>) => r.map((x) => x.outcome.kind === "refused" ? `refused:${x.outcome.code}` : x.outcome.kind);

describe("allowing and taking back chosen files", () => {
  test("three files allowed: three calls for that agent alone, and every other allowance stays", async () => {
    const core = start();
    const r = await applyAccess(core, [A, B, C], { agent: "beta", can: "edit" });
    expect([kinds(r), summary(r)]).toEqual([["applied", "applied", "applied"], "all"]);
    expect(core.writes.map((w) => `${w.verb} ${w.file.path} ${w.agent}`)).toEqual([`allow ${A.path} beta`, `allow ${B.path} beta`, `allow ${C.path} beta`]);
    expect([core.now(A, "gamma"), core.now(OTHER, "beta")]).toEqual(["read", "edit"]);
  });

  test("a refusal in the middle is part, never all, and the others still hold what was asked", async () => {
    const core = start();
    core.faults = [{ at: 2, kind: "refuse", code: "unknown_file" }];
    const r = await applyAccess(core, [A, B, C], { agent: "beta", can: "read" });
    expect([kinds(r), summary(r)]).toEqual([["applied", "refused:unknown_file", "applied"], "some"]);
    expect([core.now(A, "beta"), core.now(B, "beta"), core.now(C, "beta")]).toEqual(["read", null, "read"]);
  });

  test("an answer lost after the core wrote: read back as applied, and not sent again", async () => {
    const core = start();
    core.faults = [{ at: 2, kind: "lose" }];
    const r = await applyAccess(core, [A, B, C], { agent: "beta", can: "edit" });
    expect([kinds(r), summary(r)]).toEqual([["applied", "applied", "applied"], "all"]);
    expect(core.writes).toHaveLength(3);
  });

  test("another device took it back right after the write answered: read back as not applied, never as done", async () => {
    const core = start();
    core.faults = [{ at: 1, kind: "then", then: () => void core.revoke(A, "beta") }];
    const r = await applyAccess(core, [A], { agent: "beta", can: "edit" });
    expect([kinds(r), summary(r)]).toEqual([["refused:failed"], "none"]);
  });

  test("a request lost before the core saw it: read back as not applied", async () => {
    const core = start();
    core.faults = [{ at: 1, kind: "drop" }];
    const r = await applyAccess(core, [A, B], { agent: "beta", can: "edit" });
    expect([kinds(r), summary(r)]).toEqual([["refused:failed", "applied"], "some"]);
    expect(core.now(A, "beta")).toBeNull();
  });

  test("a file that already holds what was asked takes no call; a file that cannot be read takes no call either", async () => {
    const core = start();
    await applyAccess(core, [A], { agent: "beta", can: "read" });
    const r = await applyAccess(core, [A, B], { agent: "beta", can: "read" });
    expect(r.map((x) => x.sent)).toEqual([false, true]);
    core.unreadable = true;
    const blind = await applyAccess(core, [C], { agent: "beta", can: "read" });
    expect([kinds(blind), summary(blind), core.writes]).toEqual([["unknown"], "none", expect.any(Array)]);
    expect(core.writes.filter((w) => w.file === C)).toHaveLength(0);
  });

  test("taking back the chosen files touches nothing else: not another agent, not another file of the same agent", async () => {
    const core = start();
    await applyAccess(core, [A, B], { agent: "beta", can: "edit" });
    const r = await applyAccess(core, [A, B, C], { agent: "beta", can: null });
    expect([kinds(r), summary(r)]).toEqual([["applied", "applied", "already"], "all"]);
    expect(core.writes.filter((w) => w.verb === "revoke").map((w) => w.file.path)).toEqual([A.path, B.path]);
    expect([core.now(A, "gamma"), core.now(OTHER, "beta")]).toEqual(["read", "edit"]);
  });
});
