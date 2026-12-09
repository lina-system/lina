//! The talk route of `lina-core serve` with each turn on the real engine (`lina-engine lina`, built from `engine/`),
//! against a test store and the scripted model (lina#117): what the person sees of a turn, held at the frame boundary.
//! The ordinary Rust lane builds no engine and does not build these tests: the target needs the `engine` feature. The
//! `Engine contract` job runs them, with `LINA_ENGINE` set to the binary.

use lina_mock_magpie as magpie;
mod server;
mod support;

#[path = "talk/approval_card.rs"]
mod approval_card;
#[path = "talk/brain.rs"]
mod brain;
#[path = "talk/briefing.rs"]
mod briefing;
#[path = "talk/call_records.rs"]
mod call_records;
#[path = "talk/channels.rs"]
mod channels;
#[path = "talk/clarify.rs"]
mod clarify;
#[path = "talk/compact.rs"]
mod compact;
#[path = "talk/compress.rs"]
mod compress;
#[path = "talk/compress_order.rs"]
mod compress_order;
#[path = "talk/desk_inbox.rs"]
mod desk_inbox;
#[path = "talk/ended.rs"]
mod ended;
#[path = "talk/engine_broken_arguments.rs"]
mod engine_broken_arguments;
#[path = "talk/engine_folder_gone.rs"]
mod engine_folder_gone;
#[path = "talk/engine_images.rs"]
mod engine_images;
#[path = "talk/engine_left_running.rs"]
mod engine_left_running;
#[path = "talk/engine_masks.rs"]
mod engine_masks;
#[path = "talk/engine_mcp_sources.rs"]
mod engine_mcp_sources;
#[path = "talk/engine_mentions.rs"]
mod engine_mentions;
#[path = "talk/engine_round_bound.rs"]
mod engine_round_bound;
#[path = "talk/engine_scratch.rs"]
mod engine_scratch;
#[path = "talk/engine_search.rs"]
mod engine_search;
#[path = "talk/engine_skill_view.rs"]
mod engine_skill_view;
#[path = "talk/engine_skills.rs"]
mod engine_skills;
#[path = "talk/engine_sources.rs"]
mod engine_sources;
#[path = "talk/engine_task_effort.rs"]
mod engine_task_effort;
#[path = "talk/engine_todo.rs"]
mod engine_todo;
#[path = "talk/engine_tool_limit.rs"]
mod engine_tool_limit;
#[path = "talk/engine_variants.rs"]
mod engine_variants;
#[path = "talk/engine_web_search.rs"]
mod engine_web_search;
#[path = "talk/external.rs"]
mod external;
#[path = "talk/failure.rs"]
mod failure;
#[path = "talk/images.rs"]
mod images;
#[path = "talk/look_up.rs"]
mod look_up;
#[path = "talk/mcp_servers.rs"]
mod mcp_servers;
#[path = "talk/memory.rs"]
mod memory;
#[path = "talk/model_calls.rs"]
mod model_calls;
#[path = "talk/nightly.rs"]
mod nightly;
#[path = "talk/pages.rs"]
mod pages;
#[path = "talk/patch.rs"]
mod patch;
#[path = "talk/point.rs"]
mod point;
#[path = "talk/queue.rs"]
mod queue;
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
#[path = "talk/secrets_file.rs"]
mod secrets_file;
#[path = "talk/shutdown.rs"]
mod shutdown;
#[path = "talk/skill_roles.rs"]
mod skill_roles;
#[path = "talk/skills.rs"]
mod skills;
#[path = "talk/ssh_grant.rs"]
mod ssh_grant;
#[path = "talk/steer.rs"]
mod steer;
#[path = "talk/stop.rs"]
mod stop;
#[path = "talk/stop_cards.rs"]
mod stop_cards;
#[path = "talk/telegram.rs"]
mod telegram;
#[path = "talk/terminal.rs"]
mod terminal;
#[path = "talk/todo_close.rs"]
mod todo_close;
#[path = "talk/todo_own.rs"]
mod todo_own;
#[path = "talk/turn.rs"]
mod turn;
#[path = "talk/unanswered_card.rs"]
mod unanswered_card;
#[path = "talk/vectors.rs"]
mod vectors;
#[path = "talk/work_list.rs"]
mod work_list;
#[path = "talk/work_search.rs"]
mod work_search;
#[path = "talk/write_file.rs"]
mod write_file;

// What the modules share.
#[allow(dead_code, reason = "the modules use the helpers they need")]
#[path = "talk/harness.rs"]
mod harness;
#[allow(unused_imports, reason = "the modules use the helpers they need")]
use harness::*;
