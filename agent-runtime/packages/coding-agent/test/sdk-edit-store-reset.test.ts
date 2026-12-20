import { afterEach, beforeEach, describe, expect, it } from "bun:test";
import { getBundledModel } from "@lina-agent-runtime/catalog/models";
import { Settings } from "@lina-agent-runtime/coding-agent/config/settings";
import { getEditStore } from "@lina-agent-runtime/coding-agent/edit/store";
import { AgentRegistry } from "@lina-agent-runtime/coding-agent/registry/agent-registry";
import type { AgentSession } from "@lina-agent-runtime/coding-agent/session/agent-session";
import { SessionManager } from "@lina-agent-runtime/coding-agent/session/session-manager";
import type { ToolSession } from "@lina-agent-runtime/coding-agent/tools";
import { EditStore, hashlineFileHash } from "@lina-agent-runtime/natives";
import { LeanSessionKit } from "./helpers/sdk-lean-session";

const ADVISOR_MODEL = "anthropic/claude-sonnet-4-5";

/** The tool session a tool runs against: the sdk-built host context, not the AgentSession's own lazy field. */
const toolSessionOf = (tool: object | undefined): ToolSession => Reflect.get(tool ?? {}, "session");

describe("sdk edit-store session reset", () => {
	let kit: LeanSessionKit;
	let file: string;
	beforeEach(() => {
		kit = new LeanSessionKit("@omp-edit-store-reset-", { keys: ["anthropic"] });
		file = kit.dir.join("a.rs");
	});
	afterEach(() => kit[Symbol.asyncDispose](), 60_000);

	function createSession(): Promise<AgentSession> {
		const dir = kit.dir.path();
		const settings = Settings.isolated({
			"async.enabled": false,
			"computer.enabled": false,
			"compaction.enabled": false,
			"todo.enabled": false,
		});
		settings.setModelRole("default", ADVISOR_MODEL);
		return kit.start({
			sessionManager: SessionManager.create(dir, dir),
			agentRegistry: new AgentRegistry(),
			settings,
			model: getBundledModel("anthropic", "claude-sonnet-4-5"),
			workspaceTree: { rootPath: dir, rendered: "", truncated: false, totalLines: 0, agentsMdFiles: [] },
			skipPythonPreflight: undefined,
		});
	}

	it("clears the tool-side hashline store on /new so stale tags stop resolving (#13370)", async () => {
		const session = await createSession();
		const toolSession = toolSessionOf(session.getToolByName("read"));
		const toolStore = getEditStore(toolSession);
		const tag = toolStore.recordSnapshot(file, "alpha\nbeta\n", undefined);
		expect(toolStore.byHashText(file, tag)).toBe("alpha\nbeta\n");

		await session.newSession();

		// The tool session starts a fresh conversation state: the stale tag can't be "issued in this session".
		expect(getEditStore(toolSession).byHashText(file, tag)).toBeNull();
		// The replaced store is emptied and closed.
		expect(toolStore.headText(file)).toBeNull();
	}, 30_000);

	it("dispose clears and closes a session's edit stores", async () => {
		// Regression: a parked subagent's disposed session kept its edit stores full (up to 64 MiB of native snapshots
		// each) and a tool call in flight at dispose filled them again. The read tool snapshots into the tool session's
		// store, and so do `@file` mentions in an sdk-built session; one built without a tool session keeps mentions in
		// its own. Each store either holds a snapshot at dispose, or no call made it yet, and then the store a late
		// call's getter finds must not be an open one.
		const late = "recorded by a late call\n";
		const seen: Record<string, Record<string, string | null>> = {};
		for (const recordedBeforeDispose of [true, false]) {
			const session = await createSession();
			await Bun.write(file, "on disk\n");
			const toolSession = toolSessionOf(session.getToolByName("read"));
			const stores: Array<[string, () => EditStore]> = [
				["tool session's store", () => getEditStore(toolSession)],
				["session's own store", () => (session.editStore ??= new EditStore())],
			];
			if (recordedBeforeDispose) {
				for (const [, store] of stores) store().recordSnapshot(file, "recorded before dispose\n", undefined);
			} else {
				expect(toolSession.state?.editStore).toBeUndefined();
				expect(session.editStore).toBeUndefined();
			}

			await session.dispose();

			for (const [name, store] of stores) {
				const released = store();
				const row: Record<string, string | null> = {};
				if (recordedBeforeDispose) row.keptAtDispose = released.headText(file);
				row.lateTag = released.recordSnapshot(file, late, undefined);
				row.keptLate = released.headText(file);
				row.lateFileTag = released.recordSnapshotFile(file);
				seen[`${name}, ${recordedBeforeDispose ? "recorded before dispose" : "not made before dispose"}`] = row;
			}
		}
		// One assertion, so a failure shows every row.
		const closed = { lateTag: hashlineFileHash(late), keptLate: null, lateFileTag: null };
		expect(seen).toEqual({
			"tool session's store, recorded before dispose": { keptAtDispose: null, ...closed },
			"session's own store, recorded before dispose": { keptAtDispose: null, ...closed },
			"tool session's store, not made before dispose": closed,
			"session's own store, not made before dispose": closed,
		});
	}, 60_000);
});
