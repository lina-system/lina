import { expect, it } from "bun:test";
import { dropSettingsGroupShadows } from "@lina-agent-runtime/coding-agent/config/settings";

it("drops scalar group shadows without removing valid siblings or unrelated keys", () => {
	const kept = {
		task: { maxConcurrency: 4 },
		autoResume: true,
		cycleOrder: ["a", "b"],
		permissions: { allow: ["Bash"] },
		$schema: "https://example.com/settings.schema.json",
	};
	const file = "/proj/.omp/settings.json";
	expect(dropSettingsGroupShadows({ ...kept, model: "opus", auth: { broker: "nonsense" } }, file)).toEqual({
		...kept,
		auth: {},
	});
	expect(dropSettingsGroupShadows({ task: "fast" }, file)).toEqual({});
});
