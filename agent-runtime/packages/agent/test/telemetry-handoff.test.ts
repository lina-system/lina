import { describe, expect, it } from "bun:test";
import { recordHandoff, resolveTelemetry, type Span } from "../src/telemetry";

describe("recordHandoff", () => {
	it("normalizes both agents, formats A → B span name, lets caller attributes win, and passes normalized toAgent to onSpanEnd", () => {
		const spans: Array<{ name: string; attrs: Record<string, unknown>; ended: boolean }> = [];
		const onSpanEndCalls: Array<{ kind: string; agent: unknown; conversationId: unknown }> = [];
		const parentSpan = {
			setAttribute() {},
			setAttributes() {},
			setStatus() {},
			recordException() {},
			end() {},
			addEvent() {},
		} as unknown as Span;

		const telemetry = resolveTelemetry(
			{
				tracer: {
					startSpan(name: string, opts?: { attributes?: Record<string, unknown> }) {
						const rec = { name, attrs: { ...opts?.attributes }, ended: false };
						spans.push(rec);
						return {
							setAttribute(k: string, v: unknown) {
								rec.attrs[k] = v;
							},
							setAttributes(a: Record<string, unknown>) {
								Object.assign(rec.attrs, a);
							},
							setStatus() {},
							recordException() {},
							addEvent() {},
							end() {
								rec.ended = true;
							},
						} as unknown as Span;
					},
				},
				agent: { name: "DefaultTelemetryAgent", id: "default-id" },
				conversationId: "conv-1",
				normalizeAgentName: name => `norm:${name}`,
				onSpanEnd(ctx) {
					onSpanEndCalls.push({ kind: ctx.kind, agent: ctx.agent, conversationId: ctx.conversationId });
				},
			},
			"conv-1",
		);

		recordHandoff(telemetry, {
			fromAgent: { name: "Alice", id: "a1" },
			toAgent: { name: "Bob", id: "b1" },
			parent: parentSpan,
			attributes: {
				"omp.gen_ai.handoff.to_agent.name": "caller-override",
				"custom.key": "ok",
			},
		});

		expect(spans).toHaveLength(1);
		expect(spans[0]!.name).toBe("handoff norm:Alice → norm:Bob");
		expect(spans[0]!.attrs["omp.gen_ai.handoff.from_agent.name"]).toBe("norm:Alice");
		expect(spans[0]!.attrs["omp.gen_ai.handoff.from_agent.id"]).toBe("a1");
		expect(spans[0]!.attrs["omp.gen_ai.handoff.to_agent.name"]).toBe("caller-override");
		expect(spans[0]!.attrs["omp.gen_ai.handoff.to_agent.id"]).toBe("b1");
		expect(spans[0]!.attrs["custom.key"]).toBe("ok");
		expect(spans[0]!.ended).toBe(true);
		expect(onSpanEndCalls).toEqual([
			{ kind: "handoff", agent: { name: "norm:Bob", id: "b1" }, conversationId: "conv-1" },
		]);
	});
});
