use crate::magpie::Magpie;
use crate::server::Core;
use crate::support;

#[test]
fn a_core_started_on_a_fresh_home_writes_no_mcp_json() {
    let database = support::database("home_no_mcp_json");
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);
    let mcp = core.home.join("mcp.json");
    assert!(!mcp.exists(), "the core wrote {}", mcp.display());
}
