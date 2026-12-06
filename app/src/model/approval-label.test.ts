import { expect, test } from "vitest";
import { approvalLabel } from "./todos";

// lina-app#369. The codes the core's terminal danger rules send: the `code` enum of `Approval` in lina's
// docs/api/approval-client.yaml, the last field of each rule in crates/lina-core/src/tools/terminal/danger/patterns.rs.
const CORE_CODES = [
  "delete_in_root",
  "recursive_delete",
  "world_writable",
  "chown_root",
  "format_filesystem",
  "disk_copy",
  "block_device",
  "sql_drop",
  "sql_delete",
  "sql_truncate",
  "system_config",
  "system_service",
  "kill_all",
  "force_kill",
  "kill_by_regex",
  "fork_bomb",
  "pipe_to_shell",
  "process_substitution",
  "command_substitution",
  "cloud_metadata",
  "obfuscated_shell",
  "secret_upload",
  "hidden_unicode",
  "overwrite_system_file",
  "overwrite_project_config",
  "xargs_rm",
  "find_exec_rm",
  "find_dynamic",
  "find_delete",
  "dynamic_exec",
  "kill_expansion",
  "copy_system_config",
  "sensitive_path",
  "edit_sensitive",
  "edit_system_config",
  "shell_heredoc",
  "git_reset_hard",
  "git_force_push",
  "git_clean",
  "git_branch_force",
  "chmod_execute",
  "sudo_privilege",
  "package_uninstall",
];

const approval = (code: string) => ({ agent: "ag-1", request_id: "ap-1", target: "x", action_summary: "x", content_version: "v1", expires_at: 1, state: "pending" as const, code });

test("every code the core's danger rules send has a label", () => {
  expect(CORE_CODES.filter((code) => !approvalLabel(approval(code)))).toEqual([]);
});
