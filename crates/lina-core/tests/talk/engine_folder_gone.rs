//! A turn on the engine of an agent whose working folder is gone (lina#299): the engine starts elsewhere, the model
//! answers, and a file the message names is refused as it is with the folder there.

use std::fs;
use std::path::Path;

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;

use super::{alpha, events, post, text_of, workdir};

#[tokio::test]
async fn a_working_folder_that_is_gone_refuses_a_file_reference() {
    let database = support::database("engine_folder_gone");
    alpha(&database);
    let workdir = workdir(&database, "engine_folder_gone");
    fs::remove_dir_all(&workdir).unwrap();
    let file = Path::new(env!("CARGO_TARGET_TMPDIR")).join("engine_folder_gone.txt");
    fs::write(&file, "unchecked-marker-3318").unwrap();
    let magpie = Magpie::start(vec![Reply::Stream(vec!["Nothing.".into()], None)]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", &format!("Read @file:{}", file.display())).await;

    assert_eq!(
        events(&frames),
        [
            "talk.started",
            "run.started",
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ],
        "{frames:?}"
    );
    let requests = magpie.requests();
    assert_eq!(requests.len(), 1);
    let messages = requests[0].body["messages"].as_array().unwrap();
    let content = text_of(messages.last().unwrap());
    assert!(
        content.contains(&format!(
            "\n\n--- References not expanded ---\n- @file:{}: the working folder cannot be resolved",
            file.display()
        )),
        "{content:?}"
    );
    assert!(
        !requests[0]
            .body
            .to_string()
            .contains("unchecked-marker-3318"),
        "the file reached the model"
    );
}
