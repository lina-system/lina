# Provider wire fixtures

One directory per `api_mode`, one JSON file per case. Each fixture records one model request
through the Python request path: what Python sent, the raw bytes it got back, and what it made of
them. A native transport port replays the same files and must produce the same requests and the
same outcome.

- `tests/agent/transports/test_provider_wire_fixtures.py` replays every fixture through Python.
- `tests/agent/transports/record_provider_wire_fixtures.py` writes them. The cases live in
  `tests/agent/transports/_provider_wire_<api_mode>.py`. Re-record after an intended wire change
  and review the diff:

  ```
  scripts/run-in-hermes-env python -m tests.agent.transports.record_provider_wire_fixtures [api_mode ...]
  ```

Files are UTF-8 JSON. There are no pickles and no language-specific values.

## Cases

Every `api_mode` directory has these files.

| Case | What it pins |
|---|---|
| `plain_text` | One streamed text answer. |
| `tool_call` | One tool call, its arguments split across events. |
| `parallel_tool_calls` | Two tool calls in one assistant turn. |
| `reasoning_replay` | History carries an earlier reasoning or thinking turn, and the reply streams reasoning before text. The request shows how that history is replayed. |
| `rate_limited` | HTTP 429 with a retry-after and a reset header. |
| `server_error` | HTTP 500, including any retries Python makes. |
| `mid_stream_disconnect` | The connection drops after the first output. |
| `usage` | Usage accounting, with cached and reasoning tokens where the wire has them. |
| `korean_reply` | A Korean reply whose bytes split inside a syllable across two chunks. |

## Format

```json
{
  "format": 1,
  "api_mode": "chat_completions",
  "case": "plain_text",
  "description": "One streamed text answer.",
  "input": {"model": "...", "messages": [...], "tools": [...]},
  "exchanges": [{"request": {...}, "response": {...}}],
  "expected": {"result": {...}, "deltas": [...]}
}
```

`input` is what the turn hands the request builder: the model, the messages in the stored
(OpenAI chat) row shape, and the tools in OpenAI function form. A mode may add keys of its own:
`anthropic_messages` reads `route` (`"native"` builds the client as for Anthropic's own API instead
of a third-party relay, which changes thinking replay) and `reasoning_config`.

The loopback base URL is spelled `http://127.0.0.1:<PORT>` everywhere in a fixture, because the
replay port changes every run. Replace it with the real base URL in `input` before sending, and
replace the real base URL with it in what you record before comparing.

`exchanges` lists every model request in order, retries included. Requests that are not model
requests (capability or catalog probes) are not part of a fixture.

`request`:

| Key | Meaning |
|---|---|
| `method` | HTTP method. |
| `path` | Path and query, as sent. |
| `headers` | Lowercased names, sorted. Credential headers (`authorization`, `x-api-key`, `api-key`, `cookie`, `proxy-authorization`, `x-amz-security-token`) keep their scheme word and have the value replaced by `<SECRET>`. Headers set by the HTTP client library or the clock are left out: `host`, `content-length`, `connection`, `accept-encoding`, `user-agent`, `x-amz-date`, `amz-sdk-*`, `x-amz-user-agent` and `x-stainless-*`. |
| `body` | The request body parsed as JSON. Compare it as JSON, not as bytes. A body that is not JSON is `{"base64": "..."}`. |

`response`:

| Key | Meaning |
|---|---|
| `status` | HTTP status. |
| `headers` | Response headers to send. |
| `body` | A list of chunks, each `{"text": "..."}` (UTF-8) or `{"base64": "..."}` (raw bytes). Send each chunk as one HTTP chunk, in order, with chunked transfer encoding. |
| `disconnect` | Optional. When `true`, close the connection after the last chunk without the terminating chunk. |

`expected` is what Python made of the exchanges. It holds exactly one of `result` or `error`, plus
`deltas`.

- `result` is the normalized response: `content`, `tool_calls` (each `id`, `name`, `arguments`
  as a JSON string, `provider_data`), `finish_reason` in the OpenAI vocabulary, `reasoning`,
  `usage` and `provider_data`. `usage` is the canonical count: `input_tokens`, `output_tokens`,
  `cache_read_tokens`, `cache_write_tokens` and `reasoning_tokens`, or `null` when the response
  carried none.
- `error` is the failure as the turn sees it: `type` (the client error class), `status`, `reason`
  (the failover reason), `retryable`, `provider_code` (the code or type in the provider's error
  envelope) and `reset_after_seconds` (the reset window from the headers or the body, rounded).
- `deltas` are the text pieces streamed to the user, in order.

## Secrets

Fixtures hold no real key, host or account. The recorder sends the placeholder key
`wire-fixture-key`, which must never appear in a fixture, and serves on `127.0.0.1`. The test fails
on any value that looks like a credential, an email address or a URL that is not loopback.
