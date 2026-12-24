//! The approval floor (ARCHITECTURE.md principle 7): the acts that ask the person right before they run, every time.
//! Only an answer on the act's own card lets one through; a yes to an agent's question about it does not (lina#610),
//! apart from the codes in `YES_STILL_GRANTS`.
//!
//! Every approval card names a [`Code`], which is on exactly one of three lists: [`FLOOR`], [`RESERVED`] and [`PENDING`].

use crate::permissions::ask::Question;
use crate::permissions::policy::command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ground {
    /// Direct billed spending: payments, purchases, subscriptions, pay-per-use calls past an approved budget, and the
    /// budgets, allowances and limits themselves.
    Money,
    /// Delivery to other people or public channels: mail, messages, public posts, orders, and secrets sent out. A tool of
    /// an MCP server that is not marked read-only counts too: the core cannot see whom it reaches.
    Delivery,
    /// What a backup cannot undo: a forced push, a deleted remote branch or repository, a delete or a write the core
    /// keeps no copy of, a git config that can name a program a later git command runs, and a database change the core
    /// neither backs up nor copies.
    Irreversible,
}

/// The card codes on the floor, by ground, for the engine's calls and for a run's outward acts
/// (crate::permissions::outward). A pay-per-use call inside an approved budget is not here: #543 answers it.
#[rustfmt::skip]
pub const FLOOR: &[(Ground, &[&str])] = &[
    (Ground::Money, &["payment", "spend_budget", "spend_standing", "spend_limits", "spend_call", "spend_review"]),
    (Ground::Delivery, &[
        "mail_send", "secret_upload", "secret_share", "data_send", "package_publish", "remote_copy", "message_send",
        "post_publish", "comment_post", "order_place", "mcp_write",
    ]),
    (Ground::Irreversible, &[
        "git_force_push", "git_remote_delete", "repo_delete", "cloud_delete", "secret_delete", "sql_drop", "sql_truncate", "sql_delete",
        "format_filesystem", "block_device", "unkept", "write_unkept", "git_config_write", "delete_for_good",
    ]),
];

/// Cards off the floor that stay all the same: ARCHITECTURE.md gives connecting an MCP server its own approval, and only
/// the person resumes a goal they stopped (crate::goals::resume_card).
pub const RESERVED: &[&str] = &["mcp_connect", "goal_resume"];

/// Cards off the floor that later parts of lina#607 remove or turn into decision rows. Nothing new belongs here.
#[rustfmt::skip]
pub const PENDING: &[&str] = &[
    // Changes to files.
    "system_config", "overwrite_system_file", "overwrite_project_config", "copy_system_config", "sensitive_path",
    "edit_sensitive", "edit_system_config", "shell_heredoc", "git_branch_force", "world_writable", "disk_copy",
    // Deletes that run on a kept copy, and still ask by their own code where the command reaches past the hold.
    "delete_in_root", "recursive_delete", "find_delete", "find_exec_rm", "find_dynamic", "xargs_rm", "git_clean",
    "git_reset_hard",
    // Processes, services and packages.
    "system_service", "force_kill", "kill_by_regex", "kill_expansion", "chown_root", "chmod_execute",
    "package_uninstall", "sudo_privilege", "dynamic_exec",
    // Unknown code, or signs of an attack.
    "pipe_to_shell", "process_substitution", "command_substitution", "obfuscated_shell", "hidden_unicode",
    "cloud_metadata", "fork_bomb", "kill_all",
    // A web read of a private address, a run's write outside its task folder, and a recurring check.
    "private_read", "run_write", "routine_proposal",
];

/// Floor codes whose act a yes to an agent's question still grants, and whose card carries no kind label: these cards
/// had no code before they were listed, and listing them changes no answer. A later part of lina#607 ends this.
const YES_STILL_GRANTS: &[&str] = &["mcp_write", "write_unkept", "git_config_write"];

/// The code an approval card names. It exists only for a code on one of the lists above.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Code(&'static str);

pub const SPEND_BUDGET: Code = Code::listed("spend_budget");
pub const SPEND_STANDING: Code = Code::listed("spend_standing");
pub const SPEND_LIMITS: Code = Code::listed("spend_limits");
pub const SPEND_CALL: Code = Code::listed("spend_call");
pub const SPEND_REVIEW: Code = Code::listed("spend_review");
pub const SECRET_SHARE: Code = Code::listed("secret_share");
pub const SECRET_DELETE: Code = Code::listed("secret_delete");
pub const POST_PUBLISH: Code = Code::listed("post_publish");
pub const MCP_WRITE: Code = Code::listed("mcp_write");
pub const UNKEPT: Code = Code::listed("unkept");
pub const WRITE_UNKEPT: Code = Code::listed("write_unkept");
pub const GIT_CONFIG_WRITE: Code = Code::listed("git_config_write");
pub const MCP_CONNECT: Code = Code::listed("mcp_connect");
pub const GOAL_RESUME: Code = Code::listed("goal_resume");
pub const PRIVATE_READ: Code = Code::listed("private_read");
pub const RUN_WRITE: Code = Code::listed("run_write");
pub const ROUTINE_PROPOSAL: Code = Code::listed("routine_proposal");

impl Code {
    /// Panics for a code on no list, which in a constant stops the build.
    pub const fn listed(code: &'static str) -> Self {
        let mut found = holds(RESERVED, code) || holds(PENDING, code);
        let mut at = 0;
        while at < FLOOR.len() {
            found |= holds(FLOOR[at].1, code);
            at += 1;
        }
        assert!(found, "an approval card names a code on no list");
        Self(code)
    }

    pub const fn as_str(self) -> &'static str {
        self.0
    }
}

/// `codes.contains(&code)`, which a constant cannot call.
const fn holds(codes: &[&str], code: &str) -> bool {
    let code = code.as_bytes();
    let mut at = 0;
    while at < codes.len() {
        let listed = codes[at].as_bytes();
        let mut same = 0;
        while same < code.len() && same < listed.len() && code[same] == listed[same] {
            same += 1;
        }
        if same == code.len() && same == listed.len() {
            return true;
        }
        at += 1;
    }
    false
}

pub fn ground(code: &str) -> Option<Ground> {
    FLOOR
        .iter()
        .find(|(_, codes)| codes.contains(&code))
        .map(|(g, _)| *g)
}

/// Whether the act of the card a call opens takes only an answer on that card: its own code is on the floor, or, for a
/// command, any rule the command meets, apart from `YES_STILL_GRANTS`.
pub fn on_floor(question: &Question, command_text: Option<&str>) -> bool {
    let codes = command_text.map(command::asked_codes).unwrap_or_default();
    question
        .asked()
        .code
        .into_iter()
        .chain(codes)
        .any(|c| ground(c).is_some() && !YES_STILL_GRANTS.contains(&c))
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::*;

    #[test]
    fn the_floor_holds_delivery_and_what_no_backup_undoes_and_nothing_a_copy_or_reflog_undoes() {
        for (code, g) in [
            ("mail_send", Ground::Delivery), ("secret_upload", Ground::Delivery), ("secret_share", Ground::Delivery),
            ("data_send", Ground::Delivery), ("package_publish", Ground::Delivery), ("remote_copy", Ground::Delivery),
            ("cloud_delete", Ground::Irreversible),
            ("git_force_push", Ground::Irreversible), ("git_remote_delete", Ground::Irreversible), ("repo_delete", Ground::Irreversible),
            ("secret_delete", Ground::Irreversible), ("sql_drop", Ground::Irreversible), ("format_filesystem", Ground::Irreversible),
            ("unkept", Ground::Irreversible),
        ] { assert_eq!(ground(code), Some(g), "{code}"); }
        for code in ["git_branch_force", "recursive_delete", "git_reset_hard", "world_writable", "system_service", "pipe_to_shell"] {
            assert_eq!(ground(code), None, "{code}");
        }
    }

    /// The codes of the cards no command rule and no outward act opens.
    const OTHER_CARDS: &[Code] = &[
        SPEND_BUDGET, SPEND_STANDING, SPEND_LIMITS, SPEND_CALL, SPEND_REVIEW, SECRET_SHARE, SECRET_DELETE, MCP_WRITE,
        UNKEPT, WRITE_UNKEPT, GIT_CONFIG_WRITE, MCP_CONNECT, GOAL_RESUME, PRIVATE_READ, RUN_WRITE, ROUTINE_PROPOSAL,
    ];

    #[test]
    fn every_command_rule_and_card_maker_names_a_code_on_exactly_one_list_and_no_list_names_another() {
        let made: Vec<&str> = command::codes().into_iter()
            .chain(crate::permissions::outward::KINDS.iter().map(|k| k.as_str()))
            .chain(OTHER_CARDS.iter().map(|c| c.as_str()))
            .collect();
        let lists: Vec<&[&str]> = FLOOR.iter().map(|(_, codes)| *codes).chain([RESERVED, PENDING]).collect();
        for code in &made {
            let on = lists.iter().flat_map(|l| l.iter()).filter(|c| *c == code).count();
            assert_eq!(on, 1, "{code} is on {on} lists");
        }
        for code in lists.concat() { assert!(made.contains(&code), "{code} names no card"); }
    }

    #[test]
    fn a_command_is_on_the_floor_when_any_rule_it_meets_is() {
        let card = |text: &str| {
            let command::Verdict::Asks(hit) = command::verdict(text, &[]) else { panic!("{text} asks nothing") };
            crate::permissions::policy::command_card(text, hit)
        };
        for text in [
            "mail ops@example.com < note.txt", "git push --force origin main", "git push origin --delete topic",
            "git push origin :topic", "gh repo delete owner/app --yes", "chmod 777 x && sendmail ops@example.com < n",
            "psql -c 'DROP TABLE accounts'",
        ] { assert!(on_floor(&card(text), Some(text)), "{text}"); }
        for text in ["chmod 777 build", "git branch -D topic", "rm -rf build", "systemctl restart web"] {
            assert!(!on_floor(&card(text), Some(text)), "{text}");
        }
    }
}
