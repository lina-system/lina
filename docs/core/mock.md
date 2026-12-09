# The mock model

`lina-mock-magpie` (`crates/lina-mock-magpie`) plays magpie for a core that has no model outside. It answers each
model request, for the core `POST <base>/chat/completions`, with the next step of a script file. A core uses it when
`MAGPIE_BASE_URL` points at it. Nothing else in the core changes. The core's tests use the same code as a library,
and the engine's tests start the program ([Played steps](#played-steps)): it is the one helper that plays a model.

`lina-mock-magpie <script.json>` listens on a free loopback port, prints
`lina-mock-magpie: listening on http://127.0.0.1:<port>/v1` on stdout, and runs until it is killed. That address is
the value for `MAGPIE_BASE_URL`. A missing argument, an unreadable file or a bad script stops it with one line on
stderr and a failure exit code.

## The script file

A script file is a JSON array of steps. Each step is an object with one key:

| Step | What the core gets |
|---|---|
| `{"say": ["Hello. ", "How are you?"]}` | A text reply, each chunk streamed as one delta. |
| `{"say": ["One.\n[next]\nTwo."]}` | A text reply in two bubbles. A line `[next]` splits a reply into bubbles. |
| `{"call": [{"name": "terminal", "arguments": {"command": "echo hi"}}]}` | A reply that calls tools. The id of each call is `call_<step>_<call>`, both counted from 0. |
| `{"call": [{"name": "clarify", "arguments": {"question": "Which?", "choices": ["A", "B"]}}]}` | A question with options to the person ([questions.md](questions.md)). |
| `{"call": [{"name": "terminal", "arguments": {"command": "mkdir -p d && rm -r d"}}]}` | An approval. The danger scan finds the recursive `rm`, so the core asks the person first. |
| `{"slow": {"chunks": ["One ", "word ", "a time."], "pause_ms": 500}}` | A text reply with a pause after each chunk, long enough to steer or stop. |
| `{"fail": 400}` | That HTTP status with a JSON error body. |
| `{"refuse": {"status": 429, "body": "{}", "headers": {"retry-after": "120"}}}` | That HTTP status with that body and those headers; `headers` may be left out. |
| `{"parts": {"parts": [{"text": "Looking."}, {"call": {"name": "search", "arguments": {}}}], "usage": {"prompt_tokens": 11}}}` | One message whose text and calls come in that order, each in a delta of its own, then the usage when there is one. |
| `{"hold": ["Thinking"]}` | A text reply that sends its chunks and then stays open with no end. |
| `"cut"` | HTTP 200 and an event stream that has begun and ends with no terminal event, in the shape of the API asked: chat completions, `/v1/messages` or `/responses`. |

A script author needs these rules:

- A request for embeddings, `POST <base>/embeddings`, takes no step: the binary answers it 404, and a test of the
  library sets what embeds with `Magpie::embeddings`.
- Only model requests take steps, in order: a `POST` to `/chat/completions`, `/v1/messages` or `/responses`. Every
  text and call is streamed in the chat-completions shape, whichever of the three was asked. Any other request, such
  as the `GET <base>/models` of the app's model reads, gets a 404 and takes no step.
- A `call` step needs a step after it. Once the calls run, or the person declines them, the core sends the results in
  a new chat request, and that request takes the next step.
- The core retries a `fail` of 408, 429 or 5xx, up to three requests for one model step, and each retry takes the
  next step. A `fail` of 400 is final. A `say` with no chunks counts as an empty reply, which the core retries too.
- The mock answers one request at a time. While a `slow` step streams, the next request waits.
- A `slow` step that the core stops is used up. The next request takes the step after it.
- When no step is left, a chat request gets a 400 that says so, and the core does not retry it.

[`crates/lina-mock-magpie/script.example.json`](../../crates/lina-mock-magpie/script.example.json) plays seven cases in
order: a plain answer, an answer in three bubbles, a terminal call, a question with options, an approval, a slow
answer of about ten seconds, and a 400. Each `call` step is followed by the `say` that the core's next request gets.

## Played steps

`lina-mock-magpie --play` reads no script file. Each model request carries its own step as its JSON body, and the
mock answers with that step; a body that is no step gets a 400 that says why. It exits when its standard input ends,
so a test that starts it holds a pipe to it and the mock never outlives the test. This is for a test that decides each
reply itself. A played step counts as step 0, so the same step gives the same bytes in every run; the id of a call in a `parts`
step, played or scripted, is `call_<step>_<part>`, its part counted from 0.
The engine's tests use it: their stand-in for every outside address
(`engine/lina/test/recorder.ts`) records each request the engine sends and passes a model request on with the step
the test scripted for it. `LINA_MOCK_MAGPIE` names the program for those tests; without it they look in
`target/debug/`, where `cargo build -p lina-mock-magpie` puts it.

## Run a core against the mock

`scripts/mock-core.sh [script.json] [-- command [args...]]` serves a real core against the mock. It needs `cargo`
and a PostgreSQL with pgvector whose `pg_config` is on `PATH`, and the `lina-engine` binary, since every turn runs on
the engine: the one built under `engine/` ([engine.md](engine.md)), or the one `LINA_ENGINE` names. Without a script file it plays
`crates/lina-mock-magpie/script.example.json`. The script does these steps:

1. Builds `lina-core` and `lina-mock-magpie`.
2. Makes a temporary folder with `mktemp -d`, under `TMPDIR`.
3. Starts a throwaway PostgreSQL that listens on a unix socket in that folder and on no TCP port. It migrates the
   store and adds the agent `mock`.
4. Starts the mock on the script file, then `lina-core serve` on a free loopback port against the mock.
5. Prints three lines: the core's address, the token, and the agent.

```
core:  http://127.0.0.1:<port>
token: <32 hex digits>
agent: mock
```

With a command, the script runs it with `LINA_CORE_URL` and `LINA_APP_TOKEN` set and exits with its status. Without
one, the script waits until you press Ctrl-C, until it gets SIGTERM, or until the core ends.

When the script ends, it stops the core, the mock and the database, and removes the temporary folder. It does the
same when a step fails. A SIGKILL leaves them behind. A shell that is not interactive starts a background command
with SIGINT ignored, and bash cannot trap an ignored signal, so stop a script started that way with SIGTERM.

To send a message by hand, run the script without a command, then use the printed address and token in another
terminal:

```sh
curl -N -X POST -H 'Content-Type: application/json' -H 'X-Hermes-Session-Token: <token>' \
	-d '{"message":"hello"}' http://127.0.0.1:<port>/api/lina/agents/mock/talk
```

## Point the web app at the mock core

In the web app (`app/`), `vite.config.ts` makes the dev and preview servers pass
`/api/lina` on to `LINA_CORE_URL`, the events socket included. Start the dev server with the printed address:

```sh
LINA_CORE_URL=http://127.0.0.1:<port> npm run dev
```

For the preview server, run `npm run build` first, then start `npm run preview` the same way. To start the core and
the dev server in one command, run this from this repository:

```sh
scripts/mock-core.sh -- npm --prefix <app checkout> run dev
```

Type the printed token on the app's token screen. A browser test reads it from `LINA_APP_TOKEN`.
