import type { TodoItem } from "../../../client/src/api/client";
import APPROVALS from "./approvals.json" with { type: "json" };

/**
 * Approvals as the core sends them, with its words (lina#323). The words are the core's own output for each:
 * `core/src/permissions/words.rs` checks this file, so a fixture never says what the core would not.
 */
export type Approval = NonNullable<TodoItem["todo"]["approval"]>;
export const approvalOf = (name: keyof typeof APPROVALS): Approval => APPROVALS[name] as Approval;
