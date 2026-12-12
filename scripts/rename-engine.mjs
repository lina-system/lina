import { execFileSync } from "node:child_process";
import { lstatSync, readFileSync, writeFileSync } from "node:fs";
import { basename } from "node:path";

const paths = execFileSync("git", ["ls-files", "-z", "--", "engine", "crates/lina-core", "docs/core/engine.md", ".github/workflows/release.yml"], { encoding: "utf8" });
let changed = 0;
for (const file of paths.split("\0")) {
	if (!/\.(?:[cm]?[jt]sx?|rs|md|yml|kdl)$/.test(file) && basename(file) !== "package.json" && file !== "engine/bun.lock") continue;
	if (!lstatSync(file, { throwIfNoEntry: false })?.isFile()) continue;
	if (file === "engine/lina/test/legacy-natives.test.ts") continue;
	const source = readFileSync(file, "utf8");
	let text = source
		.replaceAll(/@oh-my-pi\/pi-(agent-core|ai|catalog|coding-agent|natives|utils|wire)\b/g, "@lina-engine/$1")
		.replaceAll(/@oh-my-pi\/(?:pi-)?agent\b/g, "@lina-engine/agent-core")
		.replaceAll("@oh-my-pi/omptype", "@lina-engine/schema")
		.replaceAll("@oh-my-pi/*", "@lina-engine/*")
		.replaceAll("XDG_STATE_HOME/omp", "XDG_STATE_HOME/lina-engine")
		.replaceAll(/\bPI_NATIVES_DIR\b/g, "LINA_ENGINE_NATIVES_DIR")
		.replaceAll(/\bOMP_NATIVE_CARGO_PROFILE\b/g, "LINA_ENGINE_NATIVE_CARGO_PROFILE");
	if (file === "engine/crates/natives/src/crash_handler.rs") {
		text = text.replace('const APP_NAME: &str = "omp"', 'const APP_NAME: &str = "lina-engine"')
			.replaceAll("/xdg/state/omp/", "/xdg/state/lina-engine/").replaceAll("<xdg_state_home>/omp", "<xdg_state_home>/lina-engine")
			.replaceAll("omp_dir", "app_dir").replace("matching `APP_NAME` in", "matching the state directory in");
	}
	if (file === "engine/package.json" || file === "engine/bun.lock") text = text.replace('"name": "omp"', '"name": "lina-engine"');
	if (file === "engine/packages/coding-agent/test/installed-source-resolution.test.ts") {
		text = text.replace('"@oh-my-pi", "pi-coding-agent"', '"@lina-engine", "coding-agent"');
	}
	if (file === "engine/packages/natives/test/windows-staging.test.ts") {
		text = text.replaceAll("@oh-my-pi\\\\pi-natives", "@lina-engine\\\\natives");
	}
	if (file === "engine/packages/natives/native/loader-state.js" || file === "engine/packages/natives/test/loader-candidates.test.ts") {
		text = text.replaceAll('"@oh-my-pi"', '"@lina-engine"').replaceAll(/`pi-natives(?=[@-])/g, "`natives");
	}
	if (source === text) continue;
	writeFileSync(file, text);
	changed++;
}
console.log(`Updated ${changed} files.`);
