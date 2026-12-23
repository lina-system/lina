//! Only the buffered request shown on the card can leave on a `go` response.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::{GateState, Origin, Outcome, ParsedRequest, build_upstream_head, io, refuse};

pub(super) async fn unsupported(
    client: &mut (impl AsyncWrite + Unpin),
    page: bool,
    state: &GateState,
    host: &str,
    size: Option<u64>,
) -> io::Result<()> {
    let reason = "no trusted operation matches this write";
    if !page || state.page_sends.take(state, host) {
        state
            .audit
            .record(state.held.run, host, size, Outcome::Refused, Some(reason));
        // A destination answer cannot approve an unknown operation.
        if let Err(error) = state
            .core
            .ask_send(state.held, host, size, page, state.ask_timeout)
            .await
        {
            eprintln!("could not report blocked write: {error}");
        }
    }
    refuse(client, page, 403, "Forbidden", reason).await
}

pub(super) struct Act {
    host: String,
    begin: Value,
}

pub(super) async fn prepare(
    client: &mut (impl AsyncRead + AsyncWrite + Unpin),
    req: &mut ParsedRequest,
    origin: &Origin,
    path: &str,
    size: Option<u64>,
    kind: &str,
) -> io::Result<Option<Act>> {
    // Leave room for the envelope in the core's 64 KiB card limit. Never authorize a stream
    // whose remaining bytes the gate has not seen.
    let Some(n @ 1..=32768) = size.and_then(|n| usize::try_from(n).ok()) else {
        return Ok(None);
    };
    if req
        .headers
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case("expect") && v.eq_ignore_ascii_case("100-continue"))
    {
        client.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await?;
        req.headers
            .retain(|(k, _)| !k.eq_ignore_ascii_case("expect"));
    }
    let have = req.body_prefix.len().min(n);
    req.body_prefix.resize(n, 0);
    client.read_exact(&mut req.body_prefix[have..]).await?;
    let Ok(body @ Value::Object(_)) = serde_json::from_slice(&req.body_prefix) else {
        return Ok(None);
    };
    let host = origin.to_string();
    let mut digest = Sha256::new();
    digest.update(build_upstream_head(&req.method, path, origin, &req.headers));
    digest.update(&req.body_prefix);
    let content = json!({"destination":format!("{host}{path}"),"body":body,
        "request_sha256":base16ct::lower::encode_string(&digest.finalize())});
    let begin =
        json!({"call":"begin","kind":kind,"summary":format!("{kind} to {host}"),"content":content});
    Ok(Some(Act { host, begin }))
}

impl Act {
    pub(super) async fn send(
        self,
        client: &mut (impl AsyncWrite + Unpin),
        page: bool,
        upstream: &mut (impl AsyncRead + AsyncWrite + Unpin),
        state: &GateState,
        head: &[u8],
        body: &[u8],
    ) -> io::Result<()> {
        let size = u64::try_from(body.len()).ok();
        let answer = state.core.worker_act(state.held, &self.begin).await;
        let key = match &answer {
            Ok(reply) if reply["answer"] == "go" => reply["key"].as_str(),
            _ => None,
        };
        let Some(key) = key else {
            let reason = match &answer {
                Ok(reply) if reply["answer"] == "wait" => "waiting for approval on the act card",
                Ok(_) => "the core did not authorize a new attempt",
                Err(_) => "the core did not answer",
            };
            state.audit.record(
                state.held.run,
                &self.host,
                size,
                Outcome::Refused,
                Some(reason),
            );
            return refuse(client, page, 403, "Forbidden", reason).await;
        };
        state
            .audit
            .record(state.held.run, &self.host, size, Outcome::Allowed, None);
        upstream.write_all(head).await?;
        upstream.write_all(body).await?;
        upstream.flush().await?;
        // Only a positive final response confirms delivery. A disconnect leaves the attempt
        // started, so even a lost acknowledgement never triggers an automatic resend.
        let mut status = [0; 13];
        upstream.read_exact(&mut status).await?;
        let ok = status.starts_with(b"HTTP/1.") && status[8..10] == *b" 2";
        let end = json!({"call":"end","key":key,"ok":ok.then_some(true),
            "result":if ok {"destination accepted the request"} else {"delivery uncertain"}});
        if let Err(error) = state.core.worker_act(state.held, &end).await {
            eprintln!("could not report delivery: {error}");
        }
        client.write_all(&status).await?;
        match tokio::io::copy(upstream, client).await {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {}
            Err(e) => return Err(e),
        }
        client.shutdown().await
    }
}
