# File node

A file node (`kind: file` in `devices.workers`) is a device that holds files (a NAS, for example) and is reached by
the hub over ssh with no LINA installed on it (lina#229).

Its earlier runner was removed in lina#973, so a file node currently has no runner (lina#621): it stays in the device
list, reachable and reporting its bash version, free disk, cores and load, but answers `ready: false` and takes no run
until a runner is wired for file nodes.

## Shape

```
hub                                               file node (ssh only)
lina worker hub ── FileNodeTransport ── ssh ──>   bash -c '<facts script>' lina-file-node
  verbs handled on the hub: hello, probe            bash + coreutils + /proc (no LINA, no git, no Python 3.11)
```

- **The hub answers `hello` and `probe`.** `hermes_cli/worker/file_node.py` (`FileNodeTransport`) handles `hello` and
  `probe` on the hub by running one short bash facts script (`hermes_cli/worker/file_node_bash.py`) via `bash -c` over
  ssh (a storage appliance's login shell is often not bash).
- **No runner today.** `hello` reports `kind: file`, `role: files`, `ready: false`, `capabilities: {runners: [],
  access_modes: [], verbs: [hello, probe]}` and a reason naming that no runner is configured. `probe` reports the
  node's free disk, cores and load with `ready: false`. Any other verb returns an error.
- **Nothing on the node needs Python 3.11, git or a service manager.** The facts probe uses only bash, `df`, `grep`,
  `cut`, `tail`, `tr` and `/proc`.

## Configuration

```yaml
devices:
  workers:
    files:
      host: files                    # ssh alias
      kind: file                     # pick the file-node transport
      role: files                    # the default for kind: file
      deny: [/volume1/backup, "#recycle", "#snapshot", "@*"]
      volumes: [/volume1]            # where the folder-name patterns are looked for
      root: lina-file-node           # task folders under the node's $HOME (default)
      model_check: http://127.0.0.1:3425/v1/models   # default (settings.MODEL_CHECK)
      scan_s: 300                    # time limit of the denied-folder look (default)
worker:
  access: {files-agent: full}
```

Add this node on the hub through the work settings, without editing `config.yaml` by hand:

```sh
lina worker settings set devices.workers.files '{host: files, kind: file, role: files, deny: [/volume1/backup, "#recycle", "#snapshot", "@*"], volumes: [/volume1], root: lina-file-node, model_check: "http://127.0.0.1:3425/v1/models", scan_s: 300}'
lina worker settings set worker.access.files-agent full
lina worker settings validate
lina worker hosts
```

Each `set` creates a revision; `lina worker settings rollback` undoes the last change. `kind` defaults to `lina`;
the five file-node fields above (`deny`, `volumes`, `root`, `model_check`, `scan_s`) are accepted only with
`kind: file` so existing configurations continue to load (nothing reads them while a file node has no runner). `deny`
and `volumes` may be empty lists but their entries must be non-blank text; `root` must be non-blank text,
`model_check` an http/https URL with a host, and `scan_s` a positive integer. Omitted fields use the defaults shown
above (empty `deny`/`volumes`, `root: lina-file-node`, `model_check: http://127.0.0.1:3425/v1/models`, `scan_s: 300`).
A file node cannot have `role: work` or `role: person`.

`role` applies to every device: `work` (the default; bid on), `files` (only by `--host`, never with `--repo`),
`person` (never takes work, even when named).

## Why this shape

- **Not LINA on the node.** LINA needs Python 3.11 and git; a storage appliance typically ships an older Python and no
  git, and installing a second Python and toolchain onto it is upkeep on a box whose updates the vendor owns.
- **Not a service manager.** A storage appliance often has no user systemd units, so the hub keeps all worker state
  and contacts the node over ssh alone.
