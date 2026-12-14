import * as assert from "node:assert/strict";
import { describe, it } from "node:test";
import { parseCall, ToolError } from "../src/protocol.ts";

describe("wait_for_text", () => {
  it("takes a whole number of milliseconds from 1 to 60000, or none", () => {
    for (const ms of [1, 60_000, undefined]) assert.equal((parseCall({ action: "wait_for_text", text: "x", timeout_ms: ms }) as { timeout_ms?: number }).timeout_ms, ms);
  });
  it("refuses zero, a negative, a fraction and more than a minute", () => {
    for (const ms of [0, -5, 1.5, 60_001]) {
      assert.throws(() => parseCall({ action: "wait_for_text", text: "x", timeout_ms: ms }), (error: Error) => error instanceof ToolError && /timeout_ms/.test(error.message));
    }
  });
});
