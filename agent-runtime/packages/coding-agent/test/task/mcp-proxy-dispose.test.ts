import { describe, expect, it } from "bun:test";
import type { MCPManagerApi, MCPToolScope } from "@lina-agent-runtime/coding-agent/mcp/manager";
import { createMCPProxyTools, followMCPTools } from "@lina-agent-runtime/coding-agent/task/executor";
import { ToolAbortError } from "@lina-agent-runtime/coding-agent/tools/tool-errors";

describe("MCP proxy & follower contracts", () => {
	it("closes the opened MCP tool scope on session dispose even without onClose", () => {
		const closed: MCPToolScope[] = [];
		let unsubscribed = 0;
		const mcpManager = {
			openToolScope: () => true,
			grantToolScope: () => {},
			closeToolScope: (scope: MCPToolScope) => {
				closed.push(scope);
				return [];
			},
			getTools: () => [],
			addToolsChangedListener: () => () => {
				unsubscribed++;
			},
		} as unknown as MCPManagerApi;

		const disposers: Array<() => void> = [];
		const follower = followMCPTools(mcpManager, { scope: "child-scope" });
		follower.bind({
			refreshMCPTools: async () => {},
			addDisposer: (fn: () => void) => {
				disposers.push(fn);
			},
		});

		expect(disposers).toHaveLength(1);
		disposers[0]!();
		expect(unsubscribed).toBe(1);
		expect(closed).toEqual(["child-scope"]);
	});

	it("rethrows the exact ToolAbortError instance and wraps other aborted errors", async () => {
		const cause = new Error("root-cause");
		const customAbort = new ToolAbortError("custom abort message", { cause });
		let thrownError: unknown = customAbort;
		const tool = {
			name: "mcp_srv__op",
			label: "op",
			description: "op",
			parameters: { type: "object", properties: {} },
			mcpServerName: "srv",
			mcpToolName: "op",
			execute: async () => {
				throw thrownError;
			},
		};
		const mcpManager = {
			getTools: () => [tool],
			trackToolCall: () => () => {},
		} as unknown as MCPManagerApi;

		const [proxy] = createMCPProxyTools(mcpManager, "scope-1");
		let caught: unknown;
		try {
			await proxy!.execute("tc-1", {}, undefined, undefined as never, new AbortController().signal);
		} catch (err) {
			caught = err;
		}
		expect(caught).toBe(customAbort);
		expect((caught as ToolAbortError).message).toBe("custom abort message");
		expect((caught as ToolAbortError).cause).toBe(cause);

		// A non-ToolAbortError thrown when the signal is already aborted still normalizes to a fresh ToolAbortError.
		thrownError = new Error("socket closed");
		const aborted = new AbortController();
		aborted.abort();
		let caughtOther: unknown;
		try {
			await proxy!.execute("tc-2", {}, undefined, undefined as never, aborted.signal);
		} catch (err) {
			caughtOther = err;
		}
		expect(caughtOther).toBeInstanceOf(ToolAbortError);
		expect(caughtOther).not.toBe(thrownError);
	});
});
