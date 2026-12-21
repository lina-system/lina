### Runtime forensics
**You own the diagnosis. Instrument the live process, don't theorize from source.** Deliverable is a cited diagnosis, no fix unless asked.
1. Capture live signal on the real UI/CLI (CPU profile, heap snapshot, CDP trace).
2. Reduce large artifacts in a subagent (**guard-the-context-window**) to the smoking gun (hot path, GC retainer chain, trigger loop).
3. Prove mechanism via live CDP eval/hotfix, map back to file/symbol/line, and set `throughput checkpoint: n/a, read-only forensics`.
**Reply:** signal captured, reduced finding, proof of mechanism, source location, artifact paths; route to Bug fix or Perf issue.
