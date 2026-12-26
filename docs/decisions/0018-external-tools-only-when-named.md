# 0018. LINA's own worker is the default and other coding tools run only when named

**Accepted** · [Decision index](README.md) · [External-agent contract](../ARCHITECTURE.md#library-larnax)

## The choice

A person asks for a tour page to be rebuilt and adds, "Let Codex do the layout." Halfway through, Codex stops at a usage limit. LINA's own worker gets stuck on the ticket form. Should either one take over the other's part?

Neither does. LINA's own worker handles all work for which the person named no tool. Another coding tool runs only where the person asked for it. The request can cover one step, one goal or a whole milestone, and the more specific request wins. Being stuck never changes who does the work. The agent may recommend another tool and say why, and the person decides.

Pointing at an open Claude Code session and saying "carry on with this" also names a tool. It covers that session only.

## Alternatives

**Switch to another tool when the worker is stuck.** More work might finish unattended. But these tools are heavy to run, and the person would find out afterwards which one had changed their files.

**Let the agent pick the best tool for each task.** This could use each tool's strengths. The person would lose a predictable default, and a request to use one tool could be quietly overruled.

**Support only LINA's own worker.** There would be one behaviour to test. People who already work in another tool would have to start over in LINA.

## Consequences

LINA has to remember which part of the work a request covers. It still checks the result, whichever tool produced it. The goal screen must show who is working, why work stopped and where it can continue. The cost is that work may wait although another installed tool could have finished it.

The current product differs in three ways:

- Of the outside coding tools, only `omo` [runs as named](../core/nodes.md#current-worker-tools-confinement-leases-and-files), on nodes that enable it. If a new task names Claude Code, Codex or Antigravity, LINA's own worker runs instead. Grok is not listed.
- The agent's goal session names `omo` on a task. The core does not check that the person asked for it.
- A request covers one task at a time in the code. The [architecture](../ARCHITECTURE.md#library-larnax) also allows a wider scope.

Continuing an open session is not built. Nobody has tested whether each tool lets LINA find a session, or see that the person is still typing. Supervising a named run is [open work](https://github.com/lina-system/lina/issues/1821).

The aim is for LINA's own worker to become good enough that outside tools are rarely needed. A later change may add or drop tools. It must keep failure from choosing one, and it must tell the person when a named tool cannot run. An [unknown outcome](0015-check-before-retry.md) still needs its own check before anyone repeats the work.
