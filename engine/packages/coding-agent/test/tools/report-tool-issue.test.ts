import { describe, expect, it } from "bun:test";
import { isReportIssueToolCall } from "@oh-my-pi/pi-coding-agent/tools/report-tool-issue";

describe("isReportIssueToolCall", () => {
	it("detects direct and shell report_issue calls only", () => {
		expect(isReportIssueToolCall({ name: "report_issue" })).toBe(true);
		expect(isReportIssueToolCall({ name: "bash", arguments: { command: "report_issue something went wrong" } })).toBe(
			true,
		);
		expect(isReportIssueToolCall({ name: "resolve" })).toBe(false);
		expect(isReportIssueToolCall({ name: "bash", arguments: { command: "echo report_issue" } })).toBe(false);
		expect(isReportIssueToolCall({ name: "bash" })).toBe(false);
	});
});
