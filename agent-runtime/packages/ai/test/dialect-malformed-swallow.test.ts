import { describe, expect, it } from "bun:test";
import {
	createInbandScanner,
	type Dialect,
	type InbandScanEvent,
	type InbandScannerOptions,
} from "@lina-agent-runtime/ai/dialect";

function scanChunks(
	dialect: Dialect,
	chunks: readonly string[],
	options: InbandScannerOptions = {},
): InbandScanEvent[] {
	const scanner = createInbandScanner(dialect, options);
	const events: InbandScanEvent[] = [];
	for (const chunk of chunks) events.push(...scanner.feed(chunk));
	events.push(...scanner.flush());
	const ids = new Map<string, string>();
	return events.map(event => {
		if (!("id" in event)) return event;
		let normalized = ids.get(event.id);
		if (normalized === undefined) {
			normalized = `call_${ids.size}`;
			ids.set(event.id, normalized);
		}
		return { ...event, id: normalized };
	});
}

function splitAt(text: string, size: number): string[] {
	const chunks: string[] = [];
	for (let i = 0; i < text.length; i += size) chunks.push(text.slice(i, i + size));
	return chunks;
}

function coalesceText(events: readonly InbandScanEvent[]): InbandScanEvent[] {
	const out: InbandScanEvent[] = [];
	for (const event of events) {
		const prev = out.at(-1);
		if (event.type === "text" && prev?.type === "text") {
			out[out.length - 1] = { type: "text", text: prev.text + event.text };
		} else if (event.type === "thinkingDelta" && prev?.type === "thinkingDelta") {
			out[out.length - 1] = { type: "thinkingDelta", delta: prev.delta + event.delta };
		} else {
			out.push(event);
		}
	}
	return out;
}

describe("in-band dialect scanners swallow malformed and unclosed tool calls", () => {
	it("xml swallows trailing markup after an unclosed invoke with parseThinking enabled", () => {
		const chunks = ['t <invoke name="bash"></invokec', "mdl", "t;<|bash한글"];
		const expected: InbandScanEvent[] = [
			{ type: "text", text: "t " },
			{ type: "toolStart", id: "call_0", name: "bash" },
		];
		expect(scanChunks("xml", chunks, { parseThinking: true })).toEqual(expected);

		const joined = chunks.join("");
		for (const size of [1, 2, 3, 5, 7, joined.length]) {
			expect(coalesceText(scanChunks("xml", splitAt(joined, size), { parseThinking: true }))).toEqual(expected);
		}
	});

	it("anthropic, minimax, and xml swallow unclosed invoke, parameter, and thinking tails at any boundary", () => {
		for (const dialect of ["anthropic", "minimax", "xml"] as const) {
			for (const parseThinking of [false, true]) {
				const invokeText = 'pre <invoke name="bash"></invokecmdlt;<|bash한글';
				const invokeExpected: InbandScanEvent[] = [
					{ type: "text", text: "pre " },
					{ type: "toolStart", id: "call_0", name: "bash" },
				];
				for (const size of [1, 3, 8, invokeText.length]) {
					expect(coalesceText(scanChunks(dialect, splitAt(invokeText, size), { parseThinking }))).toEqual(
						invokeExpected,
					);
				}

				const paramText = '<invoke name="bash"><parameter name="cmd">ls</parameterx<bar';
				const paramExpected: InbandScanEvent[] = [
					{ type: "toolStart", id: "call_0", name: "bash" },
					{ type: "toolArgDelta", id: "call_0", name: "bash", key: "cmd", delta: "ls" },
				];
				expect(scanChunks(dialect, [paramText], { parseThinking })).toEqual(paramExpected);
			}

			const thinkText = "<thinking>abc</thinkx<def";
			const thinkEvents = coalesceText(scanChunks(dialect, [thinkText], { parseThinking: true }));
			expect(thinkEvents).toEqual([
				{ type: "thinkingStart" },
				{ type: "thinkingDelta", delta: "abc</thinkx<def" },
				{ type: "thinkingEnd", thinking: "abc</thinkx<def" },
			]);
		}
	});

	it("glm swallows malformed arg_key close and unclosed arg_value without leaking markup", () => {
		const leadChunks = [
			"t <",
			"tool_cal",
			"l>bash\n<arg_key>cmd</arg_ke >",
			"\n<arg_value></arg_value>\n</tool_call>",
		];
		const leadExpected: InbandScanEvent[] = [
			{ type: "text", text: "t " },
			{ type: "toolStart", id: "call_0", name: "bash" },
		];
		expect(scanChunks("glm", leadChunks, { parseThinking: false })).toEqual(leadExpected);

		const joinedLead = leadChunks.join("");
		for (const size of [1, 2, 3, 5, 11, joinedLead.length]) {
			expect(coalesceText(scanChunks("glm", splitAt(joinedLead, size), { parseThinking: false }))).toEqual(
				leadExpected,
			);
		}

		const fuzzChunks = [
			"<tool_call>none\n<arg_key>",
			"c<rg_key",
			">\n<arg_value>3</arg",
			"_va",
			"lu",
			"e",
			">\n",
			"</tool_call>",
		];
		expect(scanChunks("glm", fuzzChunks, { parseThinking: true })).toEqual([
			{ type: "toolStart", id: "call_0", name: "none" },
		]);

		const unclosedValue = "<tool_call>bash\n<arg_key>cmd</arg_key>\n<arg_value>echo hi\n</tool_call>";
		for (const size of [1, 4, unclosedValue.length]) {
			const events = scanChunks("glm", splitAt(unclosedValue, size), { parseThinking: true });
			expect(events.filter(event => event.type === "text")).toEqual([]);
			expect(events[0]).toEqual({ type: "toolStart", id: "call_0", name: "bash" });
			expect(events.some(event => event.type === "toolEnd")).toBe(false);
		}
	});

	it("other swallowing dialects drop unclosed tool markup without emitting visible text", () => {
		const cases: readonly { dialect: Dialect; input: string }[] = [
			{ dialect: "hermes", input: '<tool_call>\n{"name":"bash","arguments":{"cmd":"ls"' },
			{
				dialect: "kimi",
				input: '<|tool_calls_section_begin|><|tool_call_begin|>functions.bash:0<|tool_call_argument_begin|>{"cmd":',
			},
			{ dialect: "gemini", input: "```tool_code\ndefault_api.bash(cmd='ls')" },
			{ dialect: "gemma", input: '<|tool_call>call:bash{cmd:<|"|>ls<|"|>' },
			{
				dialect: "harmony",
				input: '<|start|>assistant<|channel|>commentary to=functions.bash<|message|>{"cmd":"ls"',
			},
			{
				dialect: "deepseek",
				input: '<｜tool▁calls▁begin｜><｜tool▁call▁begin｜>bash<｜tool▁sep｜>{"cmd":"ls"',
			},
		];
		for (const { dialect, input } of cases) {
			for (const size of [1, 5, input.length]) {
				const events = scanChunks(dialect, splitAt(input, size), { parseThinking: true });
				expect(events.filter(event => event.type === "text")).toEqual([]);
			}
		}
	});
});
