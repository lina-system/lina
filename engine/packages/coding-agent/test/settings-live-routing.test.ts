import { afterEach, beforeEach, describe, expect, it, vi } from "bun:test";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import { AuthStorage, SqliteAuthCredentialStore } from "@lina-agent-runtime/ai";
import { resolveAgentModelSelection } from "@lina-agent-runtime/coding-agent/config/model-resolver";
import { cfgEditMode } from "@lina-agent-runtime/coding-agent/edit/settings";
import { Settings } from "@lina-agent-runtime/coding-agent/config/settings";
import { AgentStorage } from "@lina-agent-runtime/coding-agent/session/agent-storage";
import { createAuthStorageSettingsSync } from "@lina-agent-runtime/coding-agent/session/auth-broker-config";
import { getRetryFallbackChains } from "@lina-agent-runtime/coding-agent/session/retry-fallback-chains";
import { cfgRetryUsageReservePct } from "@lina-agent-runtime/coding-agent/session/settings";
import { cfgTaskAgentModelOverrides } from "@lina-agent-runtime/coding-agent/task/settings";
import { logger, TempDir } from "@lina-agent-runtime/utils";
import { YAML } from "bun";
import { beginSettingsTest, restoreSettingsTestState, type SettingsTestState } from "./helpers/settings-test-state";

const routing = (model: string, reservePct = 10, priority = 1) => ({
	modelRoles: { smol: `anthropic/${model}`, slow: "anthropic/strong" },
	retry: { fallbackChains: { smol: [`anthropic/${model}-fallback`] }, usageReservePct: reservePct },
	task: { agentModelOverrides: { worker: "@smol" } },
	auth: { accountPolicies: [{ provider: "live-routing-test", account: { accountId: "routing-test" }, priority }] },
});

// Stat polls run on real timers outside fake ones; wait for observed
// settings/log transitions while exercising the production poll and debounce.
async function waitFor(check: () => boolean): Promise<void> {
	const deadline = Date.now() + 3000;
	while (!check()) {
		if (Date.now() >= deadline) throw new Error("Timed out waiting for live config reload");
		await Bun.sleep(10);
	}
}

// Windows cannot rename a directory link over an existing one (EPERM), so it swaps non-atomically.
async function retargetDirLink(link: string, target: string): Promise<void> {
	if (process.platform === "win32") {
		await fs.unlink(link);
		await fs.symlink(target, link, "dir");
		return;
	}
	await fs.symlink(target, `${link}.next`, "dir");
	await fs.rename(`${link}.next`, link);
}

function selection(settings: Settings) {
	return resolveAgentModelSelection({
		settingsOverride: cfgTaskAgentModelOverrides.get(settings).worker,
		agentModel: "anthropic/agent-default",
		settings,
	});
}

describe("live routing config files", () => {
	let state: SettingsTestState | undefined;
	let tempDir: TempDir;
	let settings: Settings;
	const cleanups: Array<() => void> = [];

	beforeEach(() => {
		state = beginSettingsTest();
		delete process.env.PI_CONFIG_FILES;
		tempDir = TempDir.createSync("@pi-live-routing-");
	});

	afterEach(async () => {
		settings?.cancelPendingSaves();
		for (const cleanup of cleanups.splice(0)) cleanup();
		AgentStorage.close();
		restoreSettingsTestState(state);
		await tempDir.remove();
	});

	const writeRouting = (file: string, model: string) => Bun.write(file, YAML.stringify(routing(model)));
	const waitForRole = (role: string) => waitFor(() => settings.getModelRole("smol") === `anthropic/${role}`);

	async function start(file: string, watch = true) {
		settings = await Settings.init({ cwd: tempDir.path(), agentDir: tempDir.join("agent"), configFiles: [file] });
		if (watch) settings.startWatching();
	}

	it("applies an edit that landed before the watch was armed", async () => {
		const file = tempDir.join("routing.yml");
		await writeRouting(file, "first");
		await start(file, false);
		await writeRouting(file, "second");
		// Real-time wait, not fake timers: macOS FSEvents can still hand a just-journaled
		// write to a stream created right after it. Once journaled, only a re-read on
		// arming can apply the edit. A slow journal makes this pass vacuously, never flake.
		await Bun.sleep(100);
		settings.startWatching();
		await waitForRole("second");
		expect(getRetryFallbackChains(settings).smol).toEqual(["anthropic/second-fallback"]);
	});

	it("follows replacement of a profile ancestor symlink and watches the new target", async () => {
		const first = tempDir.join("profile-a");
		const second = tempDir.join("profile-b");
		await writeRouting(path.join(first, "config", "routing.yml"), "first");
		await writeRouting(path.join(second, "config", "routing.yml"), "second");
		const profile = tempDir.join("profile");
		await fs.symlink(first, profile, "dir");
		await start(path.join(profile, "config", "routing.yml"));
		await retargetDirLink(profile, second);
		await waitForRole("second");
		expect(selection(settings).patterns).toEqual(["anthropic/second"]);
		await writeRouting(path.join(second, "config", "routing.yml"), "third");
		await waitForRole("third");
		expect(getRetryFallbackChains(settings).smol).toEqual(["anthropic/third-fallback"]);
	});

	it("follows an intermediate file symlink replaced without touching the logical overlay", async () => {
		const first = tempDir.join("first.yml");
		const second = tempDir.join("second.yml");
		await writeRouting(first, "first");
		await writeRouting(second, "second");
		const managed = tempDir.join("managed", "current.yml");
		await fs.mkdir(path.dirname(managed));
		await fs.symlink(first, managed, "file");
		const file = tempDir.join("routing.yml");
		await fs.symlink(managed, file, "file");
		await start(file);
		await fs.symlink(second, `${managed}.next`, "file");
		await fs.rename(`${managed}.next`, managed);
		await waitForRole("second");
		expect(selection(settings).patterns).toEqual(["anthropic/second"]);
		await writeRouting(second, "third");
		await waitForRole("third");
	});

	it("keeps a value this build cannot read at its last good value while the rest of the edit applies", async () => {
		// A newer omp wrote an `edit.mode` this build lacks. Reading it would fall back to the
		// default and switch every running session's edit tool, rewriting its cached tool prefix.
		delete process.env.PI_EDIT_VARIANT;
		const file = tempDir.join("routing.yml");
		await Bun.write(file, YAML.stringify({ ...routing("first"), edit: { mode: "replace" } }));
		await start(file);
		expect(cfgEditMode.get(settings)).toBe("replace");

		await Bun.write(file, YAML.stringify({ ...routing("second"), edit: { mode: "from-a-newer-omp" } }));
		await waitForRole("second");
		expect(cfgEditMode.get(settings)).toBe("replace");

		await Bun.write(file, YAML.stringify({ ...routing("third"), edit: { mode: "patch" } }));
		await waitForRole("third");
		expect(cfgEditMode.get(settings)).toBe("patch");
	});

	it("keeps last good routing on malformed target replacement and preserves runtime overrides on recovery", async () => {
		const first = tempDir.join("profile-a");
		const second = tempDir.join("profile-b");
		await writeRouting(path.join(first, "routing.yml"), "first");
		await Bun.write(path.join(second, "routing.yml"), "modelRoles: [\n");
		const profile = tempDir.join("profile");
		await fs.symlink(first, profile, "dir");
		await start(path.join(profile, "routing.yml"));
		cfgTaskAgentModelOverrides.override(settings, { worker: "anthropic/runtime" });
		const warnings = vi.spyOn(logger, "warn");
		await retargetDirLink(profile, second);
		await waitFor(() => warnings.mock.calls.some(([message]) => message.includes("keeping last good config")));
		expect(settings.getModelRole("smol")).toBe("anthropic/first");
		expect(await Bun.file(path.join(second, "routing.yml")).text()).toBe("modelRoles: [\n");
		await writeRouting(path.join(second, "routing.yml"), "recovered");
		await waitForRole("recovered");
		expect(selection(settings).patterns).toEqual(["anthropic/runtime"]);
		expect(getRetryFallbackChains(settings).smol).toEqual(["anthropic/recovered-fallback"]);
	});
});
