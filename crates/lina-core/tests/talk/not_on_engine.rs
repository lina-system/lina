//! What the core's own loop does and a turn on the engine does not do yet. Each test names the issue that brings its
//! behaviour to the engine; it moves to tests/engine_talk.rs when that issue lands, and until then it holds the
//! behaviour here, on the loop that still serves a core started without `--engine`.

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;

use super::{alpha, post};

/// Every model request of a turn names its conversation to the gateway, a call sent again among them (lina#276).
#[tokio::test]
async fn each_request_of_a_turn_carries_the_conversation_as_its_session_id() {
    let database = support::database("talk_session_header");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Busy(0),
        Reply::Stream(vec!["Here.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Hello.").await;

    let requests = magpie.requests();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert_eq!(request.headers["session-id"], frames[0].data["session_id"]);
    }
}
