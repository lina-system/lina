//! What `lina-core serve` writes into its LINA_HOME as it starts (issue #115): the MCP servers are the engine's, read
//! from the agent's `mcp_servers` and the home's mcp.json, so the core seeds no web server into a home that has none.

use lina_mock_magpie as magpie;
#[expect(dead_code, reason = "this test only starts a core and reads its home")]
mod server;
#[expect(dead_code, reason = "this test only starts a core and reads its home")]
mod support;

use magpie::Magpie;
use server::Core;

#[test]
fn a_core_started_on_a_fresh_home_writes_no_mcp_json() {
    let database = support::database("home_no_mcp_json");
    let magpie = Magpie::start(Vec::new());

    let core = Core::start(&database, &magpie);

    let mcp = core.home.join("mcp.json");
    assert!(!mcp.exists(), "the core wrote {}", mcp.display());
}
