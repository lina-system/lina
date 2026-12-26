import { describe, expect, test } from "bun:test";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import {
	writeCachedEndpointType,
	writeCachedThinkingCapability,
	writeModelCache,
} from "@lina-agent-runtime/catalog/model-cache";
import { SqliteAuthCredentialStore } from "../src/auth-storage";

describe("model-cache missing directory mode regression", () => {
	test.each([
		{
			name: "writeModelCache",
			run: (modelsDb: string) => writeModelCache("openai", Date.now(), [], true, "fp", modelsDb),
		},
		{
			name: "writeCachedEndpointType",
			run: (modelsDb: string) =>
				writeCachedEndpointType({ provider: "openai", baseUrl: "https://example.com" }, "{}", modelsDb),
		},
		{
			name: "writeCachedThinkingCapability",
			run: (modelsDb: string) =>
				writeCachedThinkingCapability(
					{
						provider: "lina-0",
						api: "openai-completions",
						endpoint: "http://127.0.0.1:9999/v1",
						wireModelId: "m1",
					},
					'{"ok":true}',
					modelsDb,
				),
		},
	])(
		"$name leaves a missing directory absent so SqliteAuthCredentialStore creates it 0o700 under umask 022",
		async ({ run }) => {
			const prevUmask = process.umask(0o022);
			const root = fs.mkdtempSync(path.join(os.tmpdir(), "model-cache-dir-mode-"));
			try {
				const agentDir = path.join(root, "agent");
				const modelsDb = path.join(agentDir, "models.db");
				const authDb = path.join(agentDir, "agent.db");

				run(modelsDb);
				const existsAfterCache = fs.existsSync(agentDir);

				const store = await SqliteAuthCredentialStore.open(authDb);
				try {
					store.setCache("k", "v", Math.floor(Date.now() / 1000) + 60);
				} finally {
					store.close();
				}
				expect(fs.statSync(agentDir).mode & 0o777).toBe(0o700);
				expect(existsAfterCache).toBe(false);
			} finally {
				process.umask(prevUmask);
				fs.rmSync(root, { recursive: true, force: true });
			}
		},
	);
});
