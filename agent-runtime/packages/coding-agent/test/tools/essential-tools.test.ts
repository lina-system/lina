// Re-registering an essential built-in without `loadMode` must not demote it to `discoverable`: with
// `tools.commands` on that unmounts it from the top-level schema and breaks the `bash` command transport.
import { expect, it } from "bun:test";
import { type } from "@lina-agent-runtime/schema";
import { CustomToolAdapter } from "@lina-agent-runtime/coding-agent/extensibility/custom-tools/wrapper";
import { extensionToolSourceInfo } from "@lina-agent-runtime/coding-agent/extensibility/extensions/loader";
import type { ExtensionRunner } from "@lina-agent-runtime/coding-agent/extensibility/extensions/runner";
import { RegisteredToolAdapter } from "@lina-agent-runtime/coding-agent/extensibility/extensions/wrapper";
import { BUILTIN_TOOLS } from "@lina-agent-runtime/coding-agent/tools";
import {
	defaultLoadModeForToolName,
	ESSENTIAL_BUILTIN_TOOL_NAMES,
} from "@lina-agent-runtime/coding-agent/tools/essential-tools";
import { isMountableAsToolCommand } from "@lina-agent-runtime/coding-agent/tools/tool-commands";
import { toolSession } from "../helpers/tcodingagen12";

function definition(name: string) {
	return {
		name,
		label: name,
		description: `wrapped ${name}`,
		parameters: type({}),
		// No loadMode: e.g. a UI-only re-register of a built-in.
		execute: async () => ({ content: [{ type: "text" as const, text: "" }] }),
	};
}

function registered(name: string): RegisteredToolAdapter {
	const sourceInfo = extensionToolSourceInfo({ name }, "<test>");
	return new RegisteredToolAdapter(
		{ definition: definition(name), extensionPath: "<test>", sourceInfo },
		{} as ExtensionRunner,
	);
}

it("lets an explicit loadMode win over the name-based default", () => {
	expect(defaultLoadModeForToolName("read", "discoverable")).toBe("discoverable");
	expect(defaultLoadModeForToolName("some_extension_tool", "essential")).toBe("essential");
});

it.each([
	["RegisteredToolAdapter(read)", () => registered("read"), "essential"],
	["RegisteredToolAdapter(novel)", () => registered("my_ext_tool"), "discoverable"],
	["CustomToolAdapter(bash)", () => new CustomToolAdapter(definition("bash"), () => ({}) as never), "essential"],
] as const)("%s defaults to %s", (_label, create, loadMode) => {
	const adapter = create();
	expect(adapter.loadMode).toBe(loadMode);
	expect(isMountableAsToolCommand(adapter)).toBe(loadMode === "discoverable");
});

it("keeps ESSENTIAL_BUILTIN_TOOL_NAMES in sync with the tool classes that declare loadMode essential", async () => {
	const session = toolSession();
	for (const name in ESSENTIAL_BUILTIN_TOOL_NAMES) {
		const factory = BUILTIN_TOOLS[name as keyof typeof BUILTIN_TOOLS];
		expect(factory, `${name} must be a built-in factory`).toBeDefined();
		// learn/manage_skill need an autolearn backend and build null here (see autolearn-tools-gating.test.ts).
		const tool = await factory(session);
		if (!tool) continue;
		expect(tool.loadMode, `${name} must declare loadMode "essential"`).toBe("essential");
	}
});
