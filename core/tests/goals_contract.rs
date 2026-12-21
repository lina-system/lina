//! Contract tests for `lina_core::goals::contract` (lina#1884):
//! JSON shape preservation on recorded payloads and both directions of a rolling upgrade.

use lina_core::goals::contract::{
    AnsweredBy, RunAnswer, activity, check, recovery, resume, run_after, run_skills, runtime,
    sizing, worker,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

fn assert_round_trip<T: Serialize + DeserializeOwned>(recorded: Value) -> T {
    let parsed: T = serde_json::from_value(recorded.clone()).unwrap_or_else(|err| {
        panic!("failed to deserialize recorded payload {recorded}: {err}");
    });
    let encoded = serde_json::to_value(&parsed).expect("serialize contract payload");
    assert_eq!(encoded, recorded);
    parsed
}

#[test]
fn recorded_activity_fixtures_round_trip_without_shape_drift() {
    for (name, raw) in [
        ("code", include_str!("fixtures/activity/code.json")),
        ("research", include_str!("fixtures/activity/research.json")),
        ("routing", include_str!("fixtures/activity/routing.json")),
    ] {
        let recorded: Value = serde_json::from_str(raw).unwrap();
        let parsed: Vec<activity::Line> =
            serde_json::from_value(recorded.clone()).unwrap_or_else(|err| panic!("{name}: {err}"));
        assert_eq!(serde_json::to_value(&parsed).unwrap(), recorded, "{name}");
    }
}

#[test]
fn recorded_contract_payloads_keep_their_json_shape() {
    let answer = assert_round_trip::<RunAnswer>(json!({
        "todo": "11111111-1111-4111-8111-111111111111",
        "question": "Which port?",
        "answer": "8443",
        "by": "person",
    }));
    assert_eq!(answer.by, AnsweredBy::Person);

    assert_round_trip::<check::Request>(json!({
        "check_id": "22222222-2222-4222-8222-222222222222",
        "deadline": 1767225900,
        "spec": "file: out.txt",
        "fingerprint": "deadbeef",
        "head": "abc123",
    }));
    assert_round_trip::<check::Submission>(json!({
        "check_id": "22222222-2222-4222-8222-222222222222",
        "fingerprint": "deadbeef",
        "head": null,
        "observation": {
            "kind": "offline_command",
            "exit_code": 0,
            "stdout_matches": true,
            "reason": "network disabled",
        },
    }));

    for cause in [
        "exit",
        "timeout",
        "stopped",
        "authentication",
        "permission",
        "missing_binary",
        "not_handed",
        "round_limit",
    ] {
        assert_round_trip::<recovery::ReportCause>(json!(cause));
    }

    assert_round_trip::<resume::Assignment>(json!({
        "generation": 2,
        "revision": 5,
        "restore": {
            "pair": {
                "run": "33333333-3333-4333-8333-333333333333",
                "workspace_head": "0123456789abcdef",
                "generation": 2,
                "parent": 1,
                "files": {
                    "a.txt": {
                        "executable": false,
                        "size": 3,
                        "sha256": "abc",
                        "bytes": "YWJj",
                    }
                },
                "local": {},
                "large": {
                    "bin/data": "sha256:0000"
                },
                "deleted": ["old.txt"],
                "journal": "{}",
                "journal_size": 2,
                "journal_digest": "def",
            },
            "digest": "pair-digest",
        },
    }));
    assert_round_trip::<resume::Restored>(json!({
        "revision": 5,
        "digest": "pair-digest",
    }));
    assert_round_trip::<resume::Failure>(json!("large_file_mismatch"));

    assert_round_trip::<run_after::AfterFile>(json!({
        "task": 2,
        "name": "summary.md",
        "content": "aGVsbG8=",
    }));

    assert_round_trip::<run_skills::Skills>(json!({
        "version": "v1",
        "skills": [
            {
                "name": "check",
                "files": [
                    {
                        "path": "SKILL.md",
                        "executable": false,
                        "content": "IyBjaGVjaw==",
                    }
                ]
            }
        ]
    }));

    assert_round_trip::<runtime::ProtectedVersions>(json!({
        "complete": [
            {
                "node": "0.1.0",
                "engine": "0.1.0",
                "protocol": 1,
                "kit": "kit-1",
                "checkout": "main",
                "setup": "setup-hash",
                "image": "img-1",
                "tool_version": "1.2.3",
            }
        ]
    }));
    assert_round_trip::<runtime::ProtectedVersions>(json!("unknown"));

    assert_round_trip::<sizing::capacity::Live>(json!({
        "warm": [{"repo": "r", "base": "main", "commit": "abc"}],
        "avail_memory_mib": 8192,
        "avail_cpus": 4.0,
        "free_gpus": [0],
        "pressure": "ok",
        "build_runs": 1,
        "unrealized_memory_mib": 512,
        "disk_mib": 16384,
        "cap": 2,
        "idle_memory_mib": 4096,
    }));
    assert_round_trip::<sizing::capacity::Reservation>(json!({
        "memory_mib": 4096,
        "parallelism": 2.0,
        "limit_mib": 8192,
        "disk_mib": 16384,
    }));

    assert_round_trip::<worker::Engine>(json!({
        "models": [
            {
                "id": "m1",
                "api": "openai-responses",
                "base_url": "http://127.0.0.1:8080",
                "context_window": 128000,
                "max_output": 4096,
                "reasoning": true,
                "images": false,
            }
        ],
        "model": "m1",
        "effort": "medium",
        "subagents": {
            "depth": 1,
            "at_once": 2,
            "answers": 4,
            "turn_requests": 8,
        },
        "tool_limit": 300,
        "resume": true,
    }));

    assert_round_trip::<worker::Worker>(json!({
        "system_prompt": "sys",
        "brief": "do task",
        "tools": [
            {
                "name": "lina_act",
                "description": "act",
                "parameters": {"type": "object"},
                "load_mode": "essential",
            }
        ],
        "kit": {"version": "v1", "skills": []},
        "verify_steps": true,
        "agents": [],
        "edit": {"gpt-5": "apply_patch"},
    }));
}

#[test]
fn recorded_older_messages_decode_and_newer_optional_fields_stay_omitted() {
    // Older peer -> newer peer: optional fields introduced later default cleanly.
    let older_runtime = json!({
        "node": "0.1.0",
        "engine": "0.1.0",
        "protocol": 1,
        "kit": null,
        "checkout": null,
        "setup": "hash",
        "image": null,
    });
    let decoded_runtime: runtime::Runtime = serde_json::from_value(older_runtime.clone()).unwrap();
    assert_eq!(decoded_runtime.tool_version, None);
    // Newer peer -> older peer: absent optional fields are omitted so deny_unknown_fields peers accept them.
    assert_eq!(
        serde_json::to_value(&decoded_runtime).unwrap(),
        older_runtime
    );

    let older_subagent = json!({
        "seq": 1,
        "at": 1700000000,
        "kind": "subagent",
        "data": {
            "id": "part1",
            "agent": "review",
            "state": "start",
            "model": "m1",
            "tokens": 0,
        },
    });
    let decoded_line: activity::Line = serde_json::from_value(older_subagent.clone()).unwrap();
    assert_eq!(serde_json::to_value(&decoded_line).unwrap(), older_subagent);

    let older_pair = json!({
        "run": "33333333-3333-4333-8333-333333333333",
        "generation": 1,
        "parent": null,
        "files": {},
        "local": {},
        "deleted": [],
        "journal": "",
        "journal_size": 0,
        "journal_digest": "empty",
    });
    let decoded_pair: resume::Pair = serde_json::from_value(older_pair.clone()).unwrap();
    assert!(decoded_pair.workspace_head.is_none());
    assert!(decoded_pair.large.is_empty());
    assert_eq!(serde_json::to_value(&decoded_pair).unwrap(), older_pair);

    let older_live = json!({
        "avail_memory_mib": 4096,
        "avail_cpus": 2.0,
        "free_gpus": [],
        "pressure": "ok",
        "build_runs": 0,
        "unrealized_memory_mib": 0,
    });
    let decoded_live: sizing::capacity::Live = serde_json::from_value(older_live).unwrap();
    assert!(decoded_live.warm.is_empty());
    let reencoded_live = serde_json::to_value(&decoded_live).unwrap();
    assert!(reencoded_live.get("disk_mib").is_none());
    assert!(reencoded_live.get("cap").is_none());
    assert!(reencoded_live.get("idle_memory_mib").is_none());

    let older_engine = json!({
        "models": [],
        "model": "m1",
        "effort": "low",
        "subagents": {"depth": 1, "at_once": 1, "answers": 1, "turn_requests": 1},
        "tool_limit": 0,
    });
    let decoded_engine: worker::Engine = serde_json::from_value(older_engine).unwrap();
    assert!(!decoded_engine.resume);

    let older_worker = json!({
        "system_prompt": "sys",
        "brief": "brief",
        "tools": [],
        "kit": {"version": "v1", "skills": []},
    });
    let decoded_worker: worker::Worker = serde_json::from_value(older_worker).unwrap();
    assert!(!decoded_worker.verify_steps);
    assert!(decoded_worker.agents.is_empty());
    assert!(decoded_worker.edit.is_empty());
}

#[test]
fn newer_additive_fields_do_not_break_current_contract_decoders() {
    // Newer core -> older node for extensible contract envelopes without deny_unknown_fields.
    let newer_answer: RunAnswer = serde_json::from_value(json!({
        "todo": "11111111-1111-4111-8111-111111111111",
        "question": "Which port?",
        "answer": "8443",
        "by": "person",
        "future_field": true,
    }))
    .unwrap();
    assert_eq!(newer_answer.answer, "8443");

    let newer_engine: worker::Engine = serde_json::from_value(json!({
        "models": [],
        "model": "m1",
        "effort": "low",
        "subagents": {"depth": 1, "at_once": 1, "answers": 1, "turn_requests": 1},
        "tool_limit": 60,
        "resume": true,
        "future_flag": "v2",
    }))
    .unwrap();
    assert!(newer_engine.resume);

    let newer_live: sizing::capacity::Live = serde_json::from_value(json!({
        "avail_memory_mib": 4096,
        "avail_cpus": 2.0,
        "free_gpus": [],
        "pressure": "ok",
        "build_runs": 0,
        "unrealized_memory_mib": 0,
        "future_metric": 42,
    }))
    .unwrap();
    assert_eq!(newer_live.avail_memory_mib, 4096);

    let newer_assignment: resume::Assignment = serde_json::from_value(json!({
        "generation": 1,
        "revision": null,
        "restore": null,
        "future_hint": "keep",
    }))
    .unwrap();
    assert_eq!(newer_assignment.generation, 1);

    let newer_worker: worker::Worker = serde_json::from_value(json!({
        "system_prompt": "sys",
        "brief": "brief",
        "tools": [],
        "kit": {"version": "v1", "skills": []},
        "future_section": {"enabled": true},
    }))
    .unwrap();
    assert_eq!(newer_worker.brief, "brief");
}
