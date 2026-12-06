use super::*;

#[test]
fn scoped_interrupt_settles_a_published_bridge_round_without_results() {
    let (listener, url) = model();
    let affinity: serde_json::Map<_, _> = AFFINITY
        .into_iter()
        .map(|key| (key.into(), json!("session-17")))
        .collect();
    let mut host = Host::spawn();
    for (id, reason) in [("first", "interrupt"), ("second", "window_close")] {
        host.send(&json!({
            "type":"turn.start", "sid":"demo", "turn_id":id, "request_id":id,
            "cwd":std::env::current_dir().unwrap(), "terminal_backend":"local", "text":"ping",
            "turn_plan":{"tool_bridge":"tool_bridge.v1","system":"system","tools":[
                {"type":"function","function":{"name":"search_files"}},
                {"type":"function","function":{"name":"read_file"}}
            ], "model":"local","base_url":url,"params":{"session_affinity":affinity},"stream":false}
        }));
        assert_eq!(host.next()["type"], "turn.started");
        assert_eq!(event(&host.next())["type"], "message.start");
        let (socket, _) = request(&listener);
        reply(
            socket,
            "application/json",
            r#"{"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"read","type":"function","function":{"name":"read_file","arguments":"{}"}}]}}]}"#,
        );
        assert_eq!(host.next()["type"], "tool.call");

        let mut stop = json!({
            "type":"interrupt", "sid":"demo", "request_id":"stop",
            "turn_id":id, "reason":reason
        });
        let mut stale = stop.clone();
        stale["turn_id"] = json!("previous");
        let mut other_session = stop.clone();
        other_session["sid"] = json!("other");
        let mut unscoped = stop.clone();
        unscoped.as_object_mut().unwrap().remove("turn_id");
        let mut no_reason = stop.clone();
        no_reason.as_object_mut().unwrap().remove("reason");
        for ignored in [stale, other_session, unscoped, no_reason] {
            host.send(&ignored);
            let ack = host.next();
            assert_eq!(ack["type"], "interrupt.ack");
            assert_eq!(ack["applied"], false);
            assert!(ack.get("applied_ns").is_none());
        }
        let mut invalid_reason = stop.clone();
        invalid_reason["reason"] = json!("host_death");
        host.send(&invalid_reason);
        let rejected = host.next();
        assert_eq!(rejected["type"], "error");
        assert_eq!(rejected["request_id"], "stop");

        host.send(&stop);
        let ack = host.next();
        assert_eq!(ack["type"], "interrupt.ack");
        assert_eq!(ack["request_id"], "stop");
        assert_eq!(ack["applied"], true);
        let applied_ns = ack["applied_ns"].as_u64().unwrap();
        assert_eq!(event(&host.next())["payload"]["status"], "interrupted");
        let end = host.next();
        assert_eq!(end["type"], "turn.end");
        assert_eq!(end["request_id"], id);
        assert_eq!(end["turn_id"], id);
        assert_eq!(end["interrupted"], true);
        assert!(applied_ns <= end["ended_ns"].as_u64().unwrap());
        assert_eq!(
            end["new_messages"],
            json!([{"role":"user","content":"ping"}])
        );

        stop["request_id"] = json!("duplicate");
        host.send(&stop);
        let ack = host.next();
        assert_eq!(ack["request_id"], "duplicate");
        assert_eq!(ack["applied"], false);
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        listener.set_nonblocking(false).unwrap();
    }
    host.close();
}
