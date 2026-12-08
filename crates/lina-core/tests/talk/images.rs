//! Images sent with a message (lina#1072): stored with the owner's message as text and image parts, sent to the model
//! as content parts in this turn and every later one, and refused over the limit before anything is stored.

use serde_json::{Value, json};

use crate::magpie::Magpie;
use crate::server::{Core, TOKEN};
use crate::support;

use super::{alpha, client, owner};

#[tokio::test]
async fn images_over_the_limit_are_refused_and_nothing_is_stored() {
    let database = support::database("images_too_large");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);
    // One byte over 20 MiB of data URL.
    let large = format!(
        "data:image/png;base64,{}",
        "A".repeat(20 * 1024 * 1024 - 21)
    );

    let response = client()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"message": "Look at this.", "images": [large]}))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), 413);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"]["code"], "image_too_large");
    assert!(magpie.requests().is_empty());
    let counts = owner(&database)
        .await
        .query_one(
            "SELECT (SELECT count(*) FROM memory.turns), (SELECT count(*) FROM memory.messages)",
            &[],
        )
        .await
        .unwrap();
    assert_eq!((counts.get::<_, i64>(0), counts.get::<_, i64>(1)), (0, 0));
}
