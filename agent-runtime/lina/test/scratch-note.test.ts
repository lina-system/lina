/** The scratch-only extension appends the note and marks `details.scratchRefused` only under `LINA_WRITE_ROOT`. */
import { expect, test } from "bun:test";
import { createScratchNoteExtension } from "../host-tools";

function register(writeRoot: string | undefined, write?: string) {
	const previous = process.env.LINA_WRITE_ROOT;
	if (writeRoot === undefined) delete process.env.LINA_WRITE_ROOT;
	else process.env.LINA_WRITE_ROOT = writeRoot;
	let handler: ((event: Record<string, unknown>) => Record<string, unknown> | undefined) | undefined;
	try {
		const ext = createScratchNoteExtension(write);
		ext({
			on(event: string, fn: typeof handler) {
				if (event === "tool_result") handler = fn;
			},
		} as never);
	} finally {
		if (previous === undefined) delete process.env.LINA_WRITE_ROOT;
		else process.env.LINA_WRITE_ROOT = previous;
	}
	return handler;
}

test("registers no handler without LINA_WRITE_ROOT", () => {
	expect(register(undefined)).toBeUndefined();
});

test("flags bash Permission denied results while preserving existing details", () => {
	const handler = register("/tmp/scratch");
	expect(handler).toBeDefined();

	const withDetails = handler!({
		toolName: "bash",
		content: [{ type: "text", text: "touch: cannot touch '/outside/x': Permission denied" }],
		details: { exitCode: 1 },
	});
	expect(withDetails?.details).toEqual({ exitCode: 1, scratchRefused: true });
	const content = withDetails?.content as Array<{ type: string; text: string }>;
	expect(content).toHaveLength(2);
	expect(content[1].text).toContain("writes only in its scratch folder ($TMPDIR)");

	const withoutDetails = handler!({
		toolName: "bash",
		content: [{ type: "text", text: "Permission denied" }],
		details: undefined,
	});
	expect(withoutDetails?.details).toEqual({ scratchRefused: true });
});

test("ignores non-bash results and bash results without Permission denied", () => {
	const handler = register("/tmp/scratch");
	expect(handler).toBeDefined();
	expect(
		handler!({
			toolName: "read",
			content: [{ type: "text", text: "Permission denied" }],
			details: {},
		}),
	).toBeUndefined();
	expect(
		handler!({
			toolName: "bash",
			content: [{ type: "text", text: "ok" }],
			details: { exitCode: 0 },
		}),
	).toBeUndefined();
});
