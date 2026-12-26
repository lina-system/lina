import { expect, it } from "bun:test";
import { ownedTagged } from "@lina-agent-runtime/coding-agent/exec/session-processes";
import type { TaggedProcess } from "@lina-agent-runtime/natives";

function proc(pid: number, startedAt: number, envValue?: string): TaggedProcess {
	return { pid, ppid: 1, sid: pid, startedAt, command: `cmd ${pid}`, ignoresHangup: false, stopped: false, envValue };
}

it("keeps its own jobs and adopts orphaned ones, but skips live owners and invalid tags", () => {
	const foreignOwner = process.pid + 1000;
	const orphanOwner = process.pid + 2000;
	const reusedOwner = process.pid + 3000;
	const own = proc(10, 1000, `s1@${process.pid}`);
	const foreign = proc(11, 1000, `s1@${foreignOwner}`);
	const orphan = proc(12, 1000, `s1@${orphanOwner}`);
	const reused = proc(13, 1000, `s1@${reusedOwner}`);
	const other = proc(14, 1000, `s2@${process.pid}`);
	const legacy = proc(15, 1000, "s1");
	const malformed = proc(16, 1000, "s1@abc");
	const owners = [proc(foreignOwner, 500), proc(reusedOwner, 2000)];
	expect(ownedTagged("s1", [own, foreign, orphan, reused, other, legacy, malformed], () => owners)).toEqual([
		own,
		orphan,
		reused,
	]);
});
