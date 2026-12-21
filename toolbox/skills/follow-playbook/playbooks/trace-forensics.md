### Trace forensics
**You own the diagnosis from the artifact.** Read existing captures (`cpuprofile`, `.json.gz`, spindump, heapsnapshot) without re-running.
1. Parse large artifacts in a subagent (**principle-guard-the-context-window**) into a queryable form (e.g. sqlite rows per sample/frame/node).
2. Narrow to hot path, GC retainer chain, or stuck/blocked thread, map to source file/symbol/line (or report missing symbols), and diff paired captures if present (else mark hypothesis).
3. Set `throughput checkpoint: n/a, read-only forensics`; hand cited diagnosis (no fix unless asked) to Bug fix or Perf issue. **Reply:** artifact/format, reduced finding, source location, artifact paths, paired-capture confirmation.
