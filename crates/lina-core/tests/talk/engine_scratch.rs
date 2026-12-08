//! A command of a turn on the engine writes only in its conversation's scratch folder (lina#295). Landlock holds it
//! there, so the test is Linux's.
#![cfg(target_os = "linux")]

use std::fs;
use std::path::Path;

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;
use serde_json::json;

use super::{alpha, events, post, results, workdir};

/// Carried from the core's own terminal: the shell's own redirection, a program it starts, and a program that one
/// starts each fail to write outside the folder, and reading and writing inside go on as before.
#[tokio::test]
async fn on_linux_a_command_reads_anywhere_but_writes_only_in_its_scratch_folder() {
    if !lina_core::wire::landlock::available() {
        eprintln!("skipped: this kernel has no Landlock");
        return;
    }
    let database = support::database("engine_scratch");
    alpha(&database);
    let workdir = workdir(&database, "engine_scratch");
    let outside = Path::new(env!("CARGO_TARGET_TMPDIR")).join("engine_scratch_outside");
    let _ = fs::remove_dir_all(&outside);
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("seen"), "read as before\n").unwrap();
    let command = format!(
        r#"cat '{0}/seen'; echo inside > "$TMPDIR/note"; cat "$TMPDIR/note"; echo discarded > /dev/null; echo shell > '{0}/by-shell'; touch '{0}/by-program'; sh -c "echo x > '{0}/by-child'"; cp "$TMPDIR/note" '{0}/by-copy'; echo end"#,
        outside.display()
    );
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![(
            "call_write".into(),
            "bash".into(),
            json!({"command": command}),
        )]),
        // The engine's own tool writes after the command ran: only the command is held to the scratch folder.
        Reply::Calls(vec![(
            "call_tool".into(),
            "write".into(),
            json!({"path": "by-tool.txt", "content": "written by the tool\n"}),
        )]),
        Reply::Stream(vec!["Done.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Write a note.").await;

    assert_eq!(events(&frames).last(), Some(&"done"), "{frames:?}");
    let sent = magpie.requests();
    let results = results(&sent.last().unwrap().body);
    let (_, output) = &results[0];
    assert!(output.contains("read as before\ninside\n"), "{output}");
    assert!(output.contains("end"), "{output}");
    for name in ["by-shell", "by-program", "by-child", "by-copy"] {
        assert!(!outside.join(name).exists(), "{name} was written: {output}");
    }
    assert!(output.contains("hand it to a goal"), "{output}");
    assert_eq!(
        fs::read_to_string(workdir.join("by-tool.txt")).unwrap(),
        "written by the tool\n",
        "{results:?}"
    );
}
