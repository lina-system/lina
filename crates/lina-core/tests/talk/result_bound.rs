//! A tool result reaches the model whole on every route (lina#133): the gateway's own layer swaps a result above
//! about 50,000 characters for a file on its machine, so no single result the core and its engine send may pass the
//! bound, and a larger one becomes the core's block of a preview and a path the model can read in pages.

use super::*;

/// The bound of docs/core/engine.md, counted in UTF-8 bytes.
const BOUND: usize = 32_000;

fn big_reference(home: &Path) {
    write_skill(
        &home.join("skills/big"),
        "name: big\ndescription: A skill with a long reference.",
        "# Big\n",
    );
    let refs = home.join("skills/big/references");
    fs::create_dir_all(&refs).unwrap();
    let lines: String = (0..1_622)
        .map(|n| format!("reference line {n:04} of the long file\n"))
        .collect();
    fs::write(refs.join("long.md"), lines).unwrap();
}

/// `lines` lines of `width` copies of `glyph`, printed by the shell.
fn printing(glyph: &str, width: usize, lines: usize) -> String {
    let row = glyph.repeat(width);
    format!("yes {row} | head -n {lines}")
}

/// The word after `marker` in the result of `id`; a missing one is left to the test's own assertions.
fn word_after<'a>(sent: &'a [(String, String)], id: &str, marker: &str) -> &'a str {
    let text = sent.iter().find(|(c, _)| c == id).map_or("", |(_, t)| t);
    text.split_once(marker)
        .and_then(|(_, rest)| rest.split(|c: char| c.is_whitespace() || c == ']').next())
        .unwrap_or("missing")
}

fn reads(id: &str, path: &str) -> Reply {
    call1(id, "read", json!({"path": path}))
}

#[tokio::test]
async fn no_result_passes_the_bound_and_the_block_of_a_larger_one_pages() {
    let db = alpha_db("talk_result_bound");
    let h = scratch("talk_result_bound-home");
    big_reference(&h);
    let long_path = "dir/".repeat(10_000);
    let m = Magpie::answering({
        let long_path = long_path.clone();
        move |req| match results(&req.body).len() {
            0 => rcalls! {
                "call_ref" => skill_view {"name": "big", "file_path": "references/long.md"};
                "call_x" => bash {"command": printing("x", 99, 2_000)};
                "call_wide" => bash {"command": printing(&"가".repeat(20), 1, 600)};
                "call_y" => bash {"command": printing("y", 99, 200)};
                "call_long" => skill_view {"name": "big", "file_path": long_path};
            },
            5 => reads(
                "call_page",
                word_after(&results(&req.body), "call_ref", "LINA saved all of it to: "),
            ),
            6 => {
                let sent = results(&req.body);
                let spill = word_after(&sent, "call_x", "local://");
                // The footer names the raw file, which the engine refuses to read whole: its notice points to line ranges.
                let name = spill.split(':').next().unwrap_or(spill);
                reads("call_spill", &format!("local://{name}:1-40"))
            }
            _ => says("Read."),
        }
    });
    let core = core_at(&db, &m, &h);
    say_ok(&core, "Show me everything.").await;
    let sent = m.requests();
    assert_eq!(sent.len(), 4, "{} requests", sent.len());
    let first = results(&sent[1].body);
    for (id, text) in &first {
        assert!(text.len() <= BOUND, "{id} sent {} bytes", text.len());
    }
    let of = |id: &str| &first.iter().find(|(c, _)| c == id).unwrap().1;
    // The core's block of a host result, an error of one included. It opens with the tag that know-7 of the base text
    // names as LINA's own, so the agent can tell it from a note the route puts in place of a result, which also names a
    // saved file and is not the agent's to read.
    let system = vs(&sent[0].body["messages"][0], "content");
    has! { &system; "A `<lina-saved-result>` block is LINA's own: its file is yours to read in pages." };
    for id in ["call_ref", "call_long"] {
        has! { of(id); "<lina-saved-result>\nThis tool result was too large to show whole (", "LINA saved all of it to: ", "Preview (first " };
        lacks! { of(id); "Full output saved to", "persisted-output" };
    }
    has! { of("call_wide"); "가가가가" };
    let row = "y".repeat(99);
    assert_eq!(of("call_y").lines().filter(|l| *l == row).count(), 200);
    has! { of("call_x"); "xxxxxxxxxxxxxxxxxxxx" };
    // The block of the long reference pages: its path reads, in a result that holds lines of it and is no block.
    let page = results(&sent[2].body).pop().unwrap().1;
    has! { &page; "reference line 0000 of the long file" };
    lacks! { &page; "<lina-saved-result>" };
    assert!(page.len() <= BOUND);
    // The spill of the long output reads through `local://`, which the core's read rules could not judge before.
    let spill = results(&sent[3].body).pop().unwrap().1;
    has! { &spill; "xxxxxxxxxxxxxxxxxxxx" };
    lacks! { &spill; "<lina-saved-result>", "not a file path or web address" };
    assert!(spill.len() <= BOUND);
}
