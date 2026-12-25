//! What the core holds a subagent to (lina#582). A subagent is the turn that starts it with `task`, narrowed: the
//! engine gives it the turn's tools and its prompt (a conversation's without the World slot), and these limits in
//! `open`. Each call it makes reaches the core marked as a subagent's, and is answered by the rules of its turn, never
//! wider: a tool a subagent may not use is refused here, and every other call goes on to the rules the turn's own calls
//! meet.

use super::Kind;
use crate::services::AppTools;
use crate::tools::Tools;
use crate::wire::frame::{Ask, Subagents, Tier};

/// The same for a conversation turn and a goal turn, until the owner sets them.
pub const LIMITS: Subagents = Subagents {
    models: std::collections::BTreeMap::new(),
    // A subagent is one piece of work for its turn; one that splits its work again multiplies the spend out of sight.
    depth: 1,
    // Enough to look at a few sides of a question in parallel, few enough to keep the gateway's load and the spend in step.
    at_once: 4,
    // One piece of work: a search with a few dozen reads and commands fits, a subagent that loops does not.
    answers: 30,
    // Four subagents at their full answers: a turn's delegation costs at most a bounded multiple of the turn.
    turn_requests: 120,
    turn_requests_used: None,
};

/// The host tools a subagent may call: each only reads, and none speaks for the session or asks the person. Every other
/// host tool writes to the record, opens a card or plans work, which stays with the session that started the subagent.
pub const TOOLS: [&str; 8] = [
    "cache_breaks",
    "expand",
    "open",
    "recorded_failure",
    "search",
    "skill_view",
    "skills_list",
    "work_list",
];

pub const NOT_AVAILABLE: &str = "This tool is not available to a subagent. Do what you can with the other tools, and \
                                 say in your result what is left for the session that started you.";

pub const NO_SUBAGENT: &str = "This tool is not available to a subagent: a subagent does not start subagents. Do the \
                               work yourself.";

pub const GOAL_READS: &str = "This call did not run: a subagent of a goal session only reads. Say in your result what \
                              is left to do.";

pub const NO_QUESTION: &str = "This call did not run: a subagent asks the person nothing. Say in your result what the \
                               person would need to give.";

/// Why the core refuses a subagent's `ask` outright, or None when the turn's own rules decide it. A host tool that
/// passes is allowed here: its `tool_call` meets its own rules.
pub(crate) fn refusal(kind: Kind, app: AppTools, tools: &Tools, ask: &Ask) -> Option<&'static str> {
    if ask.tool == "task" {
        return Some(NO_SUBAGENT);
    }
    if tools.hosts(&ask.tool) {
        return (!TOOLS.contains(&ask.tool.as_str())).then_some(NOT_AVAILABLE);
    }
    match (kind, app) {
        (Kind::Goal, _) => (ask.tier != Tier::Read).then_some(GOAL_READS),
        (Kind::App, AppTools::Cards) => Some(super::run::NO_OWN_TOOLS),
        (Kind::App, AppTools::All) => None,
    }
}
