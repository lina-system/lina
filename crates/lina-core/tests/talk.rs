//! The talk route of `lina-core serve` (lina#1114): the real binary against a test store and a mock magpie, every
//! streamed frame validated against `AgentTalkEvent` of docs/api/talk-client.yaml.

#[cfg(target_os = "macos")]
mod macos;
use lina_mock_magpie as magpie;
mod server;
mod support;

// The parts load by #[path]: a bare `mod x;` would load tests/x.rs, also a test binary of its own.
#[path = "talk/brain.rs"]
mod brain;
#[path = "talk/briefing.rs"]
mod briefing;
#[path = "talk/channels.rs"]
mod channels;
#[path = "talk/checklist.rs"]
mod checklist;
#[path = "talk/clarify.rs"]
mod clarify;
#[path = "talk/compress.rs"]
mod compress;
#[path = "talk/compress_order.rs"]
mod compress_order;
#[path = "talk/desk_inbox.rs"]
mod desk_inbox;
#[path = "talk/ended.rs"]
mod ended;
#[path = "talk/external.rs"]
mod external;
#[path = "talk/hooks.rs"]
mod hooks;
#[path = "talk/hooks_turn.rs"]
mod hooks_turn;
#[path = "talk/hooks_webhook.rs"]
mod hooks_webhook;
#[path = "talk/images.rs"]
mod images;
#[path = "talk/look_up.rs"]
mod look_up;
#[path = "talk/mcp.rs"]
mod mcp;
#[path = "talk/mcp_elicit.rs"]
mod mcp_elicit;
#[path = "talk/mcp_gate.rs"]
mod mcp_gate;
#[path = "talk/mcp_oauth.rs"]
mod mcp_oauth;
#[path = "talk/mcp_refresh.rs"]
mod mcp_refresh;
#[path = "talk/memory.rs"]
mod memory;
#[path = "talk/nightly.rs"]
mod nightly;
#[path = "talk/not_on_engine.rs"]
mod not_on_engine;
#[path = "talk/pages.rs"]
mod pages;
#[path = "talk/parts.rs"]
mod parts;
#[path = "talk/patch.rs"]
mod patch;
#[path = "talk/point.rs"]
mod point;
#[path = "talk/question_limit.rs"]
mod question_limit;
#[path = "talk/read_file.rs"]
mod read_file;
#[path = "talk/references.rs"]
mod references;
#[path = "talk/refine.rs"]
mod refine;
#[path = "talk/remember.rs"]
mod remember;
#[path = "talk/roles.rs"]
mod roles;
#[path = "talk/round.rs"]
mod round;
#[path = "talk/search_files.rs"]
mod search_files;
#[path = "talk/secrets.rs"]
mod secrets;
#[path = "talk/skills.rs"]
mod skills;
#[path = "talk/sources.rs"]
mod sources;
#[path = "talk/steer.rs"]
mod steer;
#[path = "talk/stop.rs"]
mod stop;
#[path = "talk/telegram.rs"]
mod telegram;
#[path = "talk/terminal.rs"]
mod terminal;
#[path = "talk/terminal_secrets.rs"]
mod terminal_secrets;
#[path = "talk/todo_close.rs"]
mod todo_close;
#[path = "talk/todo_own.rs"]
mod todo_own;
#[path = "talk/vectors.rs"]
mod vectors;
#[path = "talk/web.rs"]
mod web;
#[path = "talk/work_list.rs"]
mod work_list;
#[path = "talk/work_search.rs"]
mod work_search;
#[path = "talk/write_file.rs"]
mod write_file;

// What both talk targets share. A target uses the helpers its modules need.
#[allow(
    dead_code,
    reason = "each talk target uses the helpers its own modules need"
)]
#[path = "talk/harness.rs"]
mod harness;
#[allow(
    unused_imports,
    reason = "each talk target uses the helpers its own modules need"
)]
use harness::*;
