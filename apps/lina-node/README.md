# Headless node

> **Being replaced.** `lina-core` no longer answers this program. Use [`lina-core worker`](../lina-core/README.md#workers).

On Linux or macOS, set `LINA_NODE_TOKEN` for an already joined node, then run

```sh
lina-node --serve 127.0.0.1:8080 NODE_ID STATE_DIR TOOL_NAME /absolute/path/to/worker
```

Point the node at a local core or a local forwarding endpoint that protects the
remote connection. The node speaks plain HTTP on loopback and never listens.
Use a separate private state directory per node on persistent local storage.
The node creates it with mode 0700. Pending reports contain the claim and
output in plaintext. Use encrypted storage for sensitive work. Keep the same
address, node ID and token while draining pending reports.

This client offers one slot for a trusted, single-process tool. The configured
executable gets the brief on standard input and an empty environment. It must
return UTF-8 text up to 128 KiB on standard output and start no child processes.
Other output is reported as a failure. Use a dedicated account. This adapter
does not sandbox a tool, mask secrets or prepare a project checkout.

The node polls under `/api/lina/node` and waits only on an empty poll's queue
epoch. Poll responses have a five-minute timeout and a 128 MiB size limit.
On a preparation offer it verifies the local tool and setup, releases
unsupported offers, and waits for the matching start response before running.
It saves the claim before launch. If the node dies during execution, a local
supervisor stops and reaps the worker. The next node waits for that slot,
then reports the interruption before it offers capacity.

The node sends a saved report to `/runs/{run}/end`, registering at
`/runs/{run}/end-report` first when requested. A lost acknowledgement retries
the same bytes. A stop or a stale claim replaces the report with an exit receipt.
The node retries that receipt until a successful poll.

Only for a headless peer that implements `/result`, append `--result`. That
route takes `run`, `node`, `claim_hash`, `result` and `exit_code` and acknowledges
with HTTP 200 or 204. It is separate from the [node API](../../contracts/openapi/platform-node.yaml).
The node never switches routes automatically.
