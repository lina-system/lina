use super::*;

fn start(base_url: &str) -> Value {
    let affinity = AFFINITY
        .into_iter()
        .map(|key| (key.into(), json!("session-17")))
        .collect();
    json!({
        "type":"turn.start", "sid":"demo", "turn_id":"turn", "request_id":"turn",
        "cwd": std::env::current_dir().unwrap(), "terminal_backend":"local", "text":"ping",
        "turn_plan":{"tool_bridge":"tool_bridge.v1","system":"system","tools":[
            {"type":"function","function":{"name":"search_files"}},
            {"type":"function","function":{"name":"read_file"}}
        ], "model":"local","base_url":base_url,"params":{"session_affinity":Value::Object(affinity)},
        "stream":false}
    })
}

fn model_calls(names: &[&str]) -> String {
    let calls: Vec<_> = names
        .iter()
        .enumerate()
        .map(|(index, name)| {
            json!({
                "id": format!("id-{index}"), "type":"function", "function":{
                    "name":name,"arguments": if index == 0 { r#"{"path":"demo"}"# } else { "{" }
                }
            })
        })
        .collect();
    json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":calls}}]}).to_string()
}

fn result(call: &Value, content: &str, action: Option<&str>) -> Value {
    json!({
        "type":"tool.result","v":1,"sid":call["sid"],"turn_id":call["turn_id"],
        "round_no":call["round_no"],"index":call["index"],"call_id":call["call_id"],
        "name":call["name"],"content":content,"error":null,"truncated":false,"round_action":action
    })
}

#[test]
fn streamed_bridge_calls_announce_each_named_slot_once_before_dispatch() {
    let (listener, url) = model();
    let mut host = Host::spawn();
    let mut frame = start(&url);
    frame["turn_plan"]["stream"] = json!(true);
    host.send(&frame);
    assert_eq!(host.next()["type"], "turn.started");
    assert_eq!(event(&host.next())["type"], "message.start");
    let (socket, _) = request(&listener);
    reply(
        socket,
        "text/event-stream",
        concat!(
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"a","type":"function","function":{"name":"read_file"}},{"index":1,"id":"b","type":"function","function":{"name":""}}]}}]}"#,
            "\n\n",
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{}"}},{"index":1,"function":{"name":"search_files","arguments":"{}"}}]},"finish_reason":"tool_calls"}]}"#,
            "\n\n",
            "data: [DONE]\n\n",
        ),
    );
    let next = || loop {
        let frame = host.next_raw();
        if frame["message"]["method"] != "compute_host.activity"
            && frame["message"]["params"]["type"] != "thinking.delta"
        {
            break frame;
        }
    };
    for name in ["read_file", "search_files"] {
        let frame = next();
        assert_eq!(event(&frame)["type"], "tool.generating");
        assert_eq!(event(&frame)["payload"]["name"], name);
    }
    let first = next();
    let second = next();
    assert_eq!(first["type"], "tool.call");
    assert_eq!(second["type"], "tool.call");
    host.send(&result(&first, "one", None));
    host.send(&result(&second, "two", Some("stop")));
    assert_eq!(host.next_raw()["reason"], "tool_bridge_stopped");
    host.close();
}

#[test]
fn parent_order_and_staged_calls_reach_the_model_in_every_round() {
    let (listener, url) = model();
    let server = std::thread::spawn(move || {
        let (socket, _) = request(&listener);
        reply(
            socket,
            "application/json",
            &model_calls(&["read_file", "unknown"]),
        );
        let (socket, next) = request(&listener);
        let rows = next["messages"].as_array().unwrap();
        assert_eq!(rows.len(), 5);
        assert_eq!(
            rows[2]["tool_calls"][0]["function"]["arguments"],
            "{\"path\":\"fixed\"}"
        );
        assert_eq!(rows[2]["tool_calls"][1]["function"]["name"], "search_files");
        assert_eq!(rows[2]["tool_calls"][1]["function"]["arguments"], "{}");
        assert_eq!(
            rows[3],
            json!({"role":"tool","tool_call_id":"id-1","content":"second first"})
        );
        assert_eq!(
            rows[4],
            json!({"role":"tool","tool_call_id":"id-0","content":"first last"})
        );
        reply(socket, "application/json", &model_calls(&["read_file"]));
        let (socket, next) = request(&listener);
        assert_eq!(next["messages"][6]["tool_call_id"], "id-0_d2");
        reply(
            socket,
            "application/json",
            r#"{"choices":[{"finish_reason":"stop","message":{"content":"done"}}]}"#,
        );
    });
    let mut host = Host::spawn();
    host.send(&start(&url));
    assert_eq!(host.next()["type"], "turn.started");
    assert_eq!(event(&host.next())["type"], "message.start");
    let first = host.next();
    let second = host.next();
    for (index, call) in [&first, &second].into_iter().enumerate() {
        assert_eq!(call["type"], "tool.call");
        assert_eq!(call["index"], index);
        assert_eq!(call["count"], 2);
        assert!(call.get("host_ns").is_none());
        assert_eq!(call.get("assistant").is_some(), index == 0);
    }
    assert_eq!(second["arguments"], "{");
    let mut early = result(&second, "second first", None);
    early["resolved_name"] = json!("search_files");
    host.send(&early);
    let mut last = result(&first, "first last", Some("continue"));
    last["staged_calls"] = json!([
        {"call_id":"id-0","name":"read_file","arguments":"{\"path\":\"fixed\"}"},
        {"call_id":"id-1","name":"search_files","arguments":"{}"}
    ]);
    host.send(&last);
    let next = host.next();
    assert_eq!(next["type"], "tool.call");
    assert_eq!(next["round_no"], 2);
    assert_eq!(next["name"], "read_file");
    host.send(&result(&next, "done reading", Some("continue")));
    assert_eq!(event(&host.next())["type"], "message.complete");
    let end = host.next();
    assert_eq!(end["type"], "turn.end");
    assert_eq!(end["messages"][2]["tool_name"], "search_files");
    assert_eq!(end["messages"][3]["content"], "first last");
    host.close();
    server.join().unwrap();
}

#[test]
fn tool_call_reasoning_reaches_parent_next_request_and_transcript() {
    let (listener, url) = model();
    let mut host = Host::spawn();
    let mut frame = start(&url);
    frame["turn_plan"]["reasoning_replay"] =
        json!({"content":true,"alias":false,"details":true,"pad":false});
    host.send(&frame);
    assert_eq!(host.next()["type"], "turn.started");
    assert_eq!(event(&host.next())["type"], "message.start");
    let (socket, _) = request(&listener);
    let mut response: Value = serde_json::from_str(&model_calls(&["read_file"])).unwrap();
    let message = &mut response["choices"][0]["message"];
    let details = json!([{"type":"reasoning.text","text":"synthetic","index":0}]);
    message["reasoning_content"] = json!("synthetic");
    message["reasoning_details"] = details.clone();
    reply(socket, "application/json", &response.to_string());
    let call = host.next();
    assert_eq!(call["type"], "tool.call");
    let check = |row: &Value| {
        assert_eq!(row["reasoning_content"], "synthetic");
        assert_eq!(row["reasoning_details"], details);
    };
    check(&call["assistant"]);
    host.send(&result(&call, "read", Some("continue")));
    let (socket, next) = request(&listener);
    check(&next["messages"][2]);
    reply(
        socket,
        "application/json",
        r#"{"choices":[{"finish_reason":"stop","message":{"content":"done"}}]}"#,
    );
    assert_eq!(event(&host.next())["type"], "message.complete");
    let end = host.next();
    assert_eq!(end["type"], "turn.end");
    check(&end["messages"][1]);
    host.close();
}

#[test]
fn a_duplicate_slot_or_a_premature_continue_terminates_the_turn() {
    for duplicate in [false, true] {
        let (listener, url) = model();
        let mut host = Host::spawn();
        host.send(&start(&url));
        assert_eq!(host.next()["type"], "turn.started");
        assert_eq!(event(&host.next())["type"], "message.start");
        let (socket, _) = request(&listener);
        reply(
            socket,
            "application/json",
            &model_calls(&["read_file", "search_files"]),
        );
        let first = host.next();
        assert_eq!(host.next()["index"], 1);
        if duplicate {
            host.send(&result(&first, "first", None));
        }
        host.send(&result(&first, "extra", Some("continue")));
        let error = host.next();
        assert_eq!(error["type"], "turn.error");
        assert_eq!(error["reason"], "tool_bridge_invalid");
        host.close();
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}

#[test]
fn bridge_admission_requires_the_capability_and_exact_advertised_pair() {
    let (listener, url) = model();
    let mut host = Host::spawn();
    for (capability, names) in [
        (None, vec!["read_file", "search_files"]),
        (Some("tool_bridge.v2"), vec!["read_file", "search_files"]),
        (Some("tool_bridge.v1"), vec!["read_file"]),
        (Some("tool_bridge.v1"), vec!["read_file", "read_file"]),
        (
            Some("tool_bridge.v1"),
            vec!["read_file", "search_files", "terminal"],
        ),
    ] {
        let mut frame = start(&url);
        frame["turn_plan"]["tool_bridge"] = json!(capability);
        frame["turn_plan"]["tools"] = json!(
            names
                .into_iter()
                .map(|name| json!({
                    "type":"function","function":{"name":name}
                }))
                .collect::<Vec<_>>()
        );
        host.send(&frame);
        assert_eq!(host.next()["reason"], "ineligible_turn");
    }
    host.close();
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn missing_model_id_is_stable_and_a_parent_stop_prevents_continuation() {
    let (listener, url) = model();
    let mut host = Host::spawn();
    host.send(&start(&url));
    assert_eq!(host.next()["type"], "turn.started");
    assert_eq!(event(&host.next())["type"], "message.start");
    let (socket, _) = request(&listener);
    reply(
        socket,
        "application/json",
        r#"{"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"type":"function","function":{"name":"read_file","arguments":"{\"path\":\"demo\"}"}}]}}]}"#,
    );
    let call = host.next();
    // hashlib.sha256(b'read_file:{"path":"demo"}:0').hexdigest()[:12]
    assert_eq!(call["call_id"], "call_ee2ee516cf0c");
    let mut stop = result(&call, "timed out", Some("stop"));
    stop["error"] = json!({"code":"outcome_unknown","effect":"unknown"});
    stop["staged_calls"] = json!([
        {"call_id":call["call_id"],"name":"read_file","arguments":"{}"}
    ]);
    stop["staged_reasoning"] = json!({"reasoning":"staged","reasoning_content":null});
    stop["staged_content"] = json!("");
    host.send(&stop);
    let error = host.next();
    assert_eq!(error["type"], "turn.error");
    assert_eq!(error["reason"], "tool_bridge_stopped");
    host.close();
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn parent_retry_reissues_model_request_without_committing_rejected_round() {
    let (listener, url) = model();
    let server = std::thread::spawn(move || {
        let (socket, first) = request(&listener);
        assert_eq!(first["messages"].as_array().unwrap().len(), 2);
        reply(
            socket,
            "application/json",
            r#"{"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"id-retry","type":"function","function":{"name":"read_file","arguments":"{"}}]}}]}"#,
        );
        let (socket, second) = request(&listener);
        assert_eq!(second["messages"].as_array().unwrap().len(), 2);
        reply(
            socket,
            "application/json",
            r#"{"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"id-retry","type":"function","function":{"name":"read_file","arguments":"{}"}}]}}]}"#,
        );
        let (socket, third) = request(&listener);
        let rows = third["messages"].as_array().unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[2]["tool_calls"][0]["id"], "id-retry");
        assert_eq!(
            rows[3],
            json!({"role":"tool","tool_call_id":"id-retry","content":"ok"})
        );
        reply(
            socket,
            "application/json",
            r#"{"choices":[{"finish_reason":"stop","message":{"content":"done"}}]}"#,
        );
    });
    let mut host = Host::spawn();
    host.send(&start(&url));
    assert_eq!(host.next()["type"], "turn.started");
    assert_eq!(event(&host.next())["type"], "message.start");
    let first = host.next();
    assert_eq!(first["type"], "tool.call");
    assert_eq!(first["call_id"], "id-retry");
    host.send(&result(&first, "", Some("retry")));

    let second = host.next();
    assert_eq!(second["type"], "tool.call");
    assert_eq!(second["round_no"], 2);
    assert_eq!(second["call_id"], "id-retry");
    host.send(&result(&second, "ok", Some("continue")));
    assert_eq!(event(&host.next())["type"], "message.complete");
    let end = host.next();
    assert_eq!(end["type"], "turn.end");
    assert_eq!(end["messages"].as_array().unwrap().len(), 4);
    host.close();
    server.join().unwrap();
}

#[test]
fn staged_content_and_dedup_calls_update_followup_and_transcript() {
    let (listener, url) = model();
    let server = std::thread::spawn(move || {
        let (socket, _) = request(&listener);
        reply(
            socket,
            "application/json",
            &json!({
                "choices": [{
                    "finish_reason": "tool_calls",
                    "message": {
                        "content": "[read_file]",
                        "tool_calls": [
                            {"id": "c1", "type": "function", "function": {"name": "read_file", "arguments": r#"{"path":"a"}"#}},
                            {"id": "c2", "type": "function", "function": {"name": "read_file", "arguments": r#"{"path": "a"}"#}}
                        ]
                    }
                }]
            })
            .to_string(),
        );
        let (socket, next) = request(&listener);
        let rows = next["messages"].as_array().unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[2]["content"], "");
        assert_eq!(rows[2]["tool_calls"].as_array().unwrap().len(), 1);
        assert_eq!(rows[2]["tool_calls"][0]["id"], "c1");
        assert_eq!(
            rows[3],
            json!({"role":"tool","tool_call_id":"c1","content":"file body"})
        );
        reply(
            socket,
            "application/json",
            r#"{"choices":[{"finish_reason":"stop","message":{"content":"done"}}]}"#,
        );
    });
    let mut host = Host::spawn();
    host.send(&start(&url));
    assert_eq!(host.next()["type"], "turn.started");
    assert_eq!(event(&host.next())["type"], "message.start");
    let first = host.next();
    let second = host.next();
    assert_eq!(first["assistant"]["content"], "[read_file]");
    host.send(&result(&second, "", None));
    let mut kept = result(&first, "file body", Some("continue"));
    kept["staged_content"] = json!("");
    kept["staged_calls"] = json!([
        {"call_id": "c1", "name": "read_file", "arguments": r#"{"path":"a"}"#}
    ]);
    host.send(&kept);
    assert_eq!(event(&host.next())["type"], "message.complete");
    let end = host.next();
    assert_eq!(end["type"], "turn.end");
    assert_eq!(end["messages"][1]["content"], "");
    assert_eq!(
        end["messages"][1]["tool_calls"].as_array().unwrap().len(),
        1
    );
    assert_eq!(end["messages"].as_array().unwrap().len(), 4);
    host.close();
    server.join().unwrap();
}

#[test]
fn streamed_reasoning_details_merge_fragments_for_parent_and_followup() {
    let (listener, url) = model();
    let mut host = Host::spawn();
    let mut frame = start(&url);
    frame["turn_plan"]["stream"] = json!(true);
    frame["turn_plan"]["reasoning_replay"] =
        json!({"content": true, "alias": false, "details": true, "pad": false});
    host.send(&frame);
    assert_eq!(host.next()["type"], "turn.started");
    assert_eq!(event(&host.next())["type"], "message.start");
    let (socket, _) = request(&listener);
    reply(
        socket,
        "text/event-stream",
        concat!(
            r#"data: {"choices":[{"delta":{"reasoning_details":[{"type":"reasoning.text","text":"step "}]}}]}"#,
            "\n\n",
            r#"data: {"choices":[{"delta":{"reasoning_details":[{"type":"reasoning.text","text":"one","signature":"sig","index":0}],"tool_calls":[{"index":0,"id":"c1","type":"function","function":{"name":"read_file","arguments":"{}"}}]}}]}"#,
            "\n\n",
            r#"data: {"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
            "\n\n",
            "data: [DONE]\n\n",
        ),
    );
    let call = host.next();
    assert_eq!(call["type"], "tool.call");
    let expected = json!([{
        "type": "reasoning.text",
        "text": "step one",
        "signature": "sig",
        "index": 0,
    }]);
    assert_eq!(call["assistant"]["reasoning_details"], expected);
    host.send(&result(&call, "read", Some("continue")));
    let (socket, next) = request(&listener);
    assert_eq!(next["messages"][2]["reasoning_details"], expected);
    reply(
        socket,
        "application/json",
        r#"{"choices":[{"finish_reason":"stop","message":{"content":"done"}}]}"#,
    );
    assert_eq!(event(&host.next())["type"], "message.complete");
    let end = host.next();
    assert_eq!(end["type"], "turn.end");
    assert_eq!(end["messages"][1]["reasoning_details"], expected);
    host.close();
}
