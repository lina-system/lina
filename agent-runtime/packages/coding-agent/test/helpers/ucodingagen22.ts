import { afterEach, beforeEach, vi } from "bun:test";
import { resetSettingsForTest } from "@lina-agent-runtime/coding-agent/config/settings";
import { AgentStorage } from "@lina-agent-runtime/coding-agent/session/agent-storage";
import { __saveDirsForTests, setAgentDir, TempDir } from "@lina-agent-runtime/utils";
import { restoreEnvValue } from "./settings-test-state";

/**
 * Points the agent dir at a fresh temp dir for each test, then puts back the profile and dirs state it found; returns
 * the temp dir's path getter. `setAgentDir` drops the active profile and both profile variables and replaces the
 * pre-profile agent dir, and the env alone cannot rebuild them, so the teardown restores a snapshot instead. Tests run
 * with `PI_CONFIG_FILES` unset so a shell overlay cannot leak into the settings they read.
 */
export function useTempAgentDir(prefix: string): () => string {
	let dir: TempDir | undefined;
	let restoreDirs: (() => void) | undefined;
	let configFiles: string | undefined;
	beforeEach(() => {
		restoreDirs = __saveDirsForTests();
		configFiles = process.env.PI_CONFIG_FILES;
		restoreEnvValue("PI_CONFIG_FILES", undefined);
		resetSettingsForTest();
		dir = TempDir.createSync(prefix);
		setAgentDir(dir.path());
	});
	afterEach(async () => {
		try {
			vi.restoreAllMocks();
			AgentStorage.close();
			resetSettingsForTest();
		} finally {
			restoreDirs?.();
			restoreEnvValue("PI_CONFIG_FILES", configFiles);
			await dir?.remove().catch(() => {});
			dir = undefined;
		}
	});
	return () => dir!.path();
}
