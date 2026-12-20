use super::*;

#[derive(Clone, Copy, Debug)]
enum Trace {
    Same,
    Alternate,
    Formatting,
    Pages,
    Revision,
    Instruction,
    Check,
    Transient,
}

fn read_step(trace: Trace, i: usize) -> Reply {
    let path = match trace {
        Trace::Pages => format!("a.txt:{i}-{i}"),
        Trace::Alternate if i.is_multiple_of(2) => "b.txt".into(),
        Trace::Formatting => format!("{}a.txt", "./".repeat(i)),
        _ => "a.txt".into(),
    };
    let args = match trace {
        Trace::Alternate if i % 4 < 2 => format!(r#"{{"intent":"read","path":"{path}"}}"#),
        Trace::Alternate => format!(r#"{{"path":"{path}", "intent":"read"}}"#),
        _ => json!({"path": path}).to_string(),
    };
    Reply::Said(vec![], vec![(format!("read{i}"), "read".into(), args)])
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_cycles_stop_only_without_new_evidence() {
    use Trace::*;
    use lina_core::goals::{self, Noted};

    let mut errors = Vec::new();
    for (trace, stop) in [
        (Same, true),
        (Alternate, true),
        (Formatting, true),
        (Pages, false),
        (Revision, false),
        (Instruction, false),
        (Check, false),
        (Transient, false),
    ] {
        let reads = match trace {
            Transient => 4,
            Same | Alternate | Formatting => 8,
            _ => 6,
        };
        let (first, begin) = held(read_step(trace, 1));
        let mut steps = vec![first];
        let mut change = None;
        for i in 2..=reads {
            if (i == 4 && matches!(trace, Revision | Instruction))
                || (i == 2 && matches!(trace, Transient))
            {
                let (step, release) = held(read_step(trace, i));
                steps.push(step);
                change = Some(release);
            } else {
                if i == 4 && matches!(trace, Check) {
                    steps.push(at_once(Reply::Calls(vec![call(
                        "check",
                        "bash",
                        json!({"command": "test -s a.txt"}),
                    )])));
                }
                steps.push(at_once(read_step(trace, i)));
            }
        }
        if !stop {
            steps.push(at_once(Reply::Calls(vec![call(
                "report",
                "bash",
                json!({"command": WRITE_REPORT}),
            )])));
        }
        steps.push(at_once(Reply::Stream(vec!["Finished.".into()], None)));
        let (h, _gate) = start(&format!("cycle_{trace:?}").to_lowercase(), steps).await;
        let (task, run) = queue_engine(
            &h,
            TaskOpts {
                brief: BRIEF,
                done_when: r#"{"nonempty_files":["report.md"]}"#,
                ..Default::default()
            },
        )
        .await;
        let (_, token) = h.join("box").await;
        let _node = h.runner("machine", &token, 1, &[]);
        wait("first request", async || {
            (!asks(&h).is_empty()).then_some(())
        })
        .await;
        let work = h.task_dir("machine", task).join("work");
        if !matches!(trace, Transient) {
            fs::write(work.join("a.txt"), "marker-a\n".repeat(8)).unwrap();
        }
        if stop {
            fs::write(work.join("report.md"), "old report").unwrap();
            fs::write(
                work.join("RESULT.md"),
                "result: done\nstands: Old.\nnext: Nothing.\nartifacts: report.md\n",
            )
            .unwrap();
        }
        fs::write(work.join("b.txt"), "marker-b\n").unwrap();
        begin.send(()).unwrap();
        if let Some(release) = change {
            let change_at = if matches!(trace, Transient) { 2 } else { 4 };
            wait("before the changed read", async || {
                (asks(&h).len() == change_at).then_some(())
            })
            .await;
            if matches!(trace, Revision | Transient) {
                fs::write(work.join("a.txt"), "marker-new\n").unwrap();
            } else {
                assert_eq!(
                    h.shared(async |tx| goals::run_note(tx, run, "Check a.txt again.").await)
                        .await,
                    Noted::Left
                );
                wait("note taken", async || {
                    activity(&h, run)
                        .await
                        .iter()
                        .any(|r| r["data"]["text"] == "taken")
                        .then_some(())
                })
                .await;
            }
            release.send(()).unwrap();
        }
        let (state, cause, _, result, _) = wait("final state", async || {
            let info = super::super::run_info(&h.store, run).await;
            matches!(
                info.0.as_str(),
                "proven" | "unverified" | "cancelled" | "rejected"
            )
            .then_some(info)
        })
        .await;
        let requests = asks(&h);
        let last = &requests.last().unwrap().body;
        let tools = texts(last, &["tool"]);
        let evidence = tools.iter().filter(|t| t.contains("marker-")).count();
        // Stop itself can end a step with an error. Count read receipts at the
        // gateway independently of the activity and the file markers.
        let executed = last["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| {
                m["role"] == "tool"
                    && m["tool_call_id"]
                        .as_str()
                        .is_some_and(|id| id.starts_with("read"))
            })
            .count();
        let rows = activity(&h, run).await;
        let successful = rows
            .iter()
            .filter(|r| {
                let d = &r["data"];
                d["name"] == "read" && d["phase"] == "end" && d["failed"] == false
            })
            .count();
        println!(
            "{trace:?} requests={} executed={executed} skipped={} evidence={evidence} {state} {cause}",
            requests.len(),
            reads.saturating_sub(executed)
        );
        let valid = if stop {
            state == "unverified"
                && cause.contains("repeated read")
                && result.is_none()
                && executed == if matches!(trace, Alternate) { 6 } else { 3 }
                && requests.len() == executed + 1
        } else {
            state == "proven" && executed == reads
        };
        let failures = usize::from(matches!(trace, Transient));
        if !valid || evidence != successful || successful + failures != executed {
            errors.push(trace);
        }
    }
    assert!(errors.is_empty(), "{errors:?}");
}
