### Added

- `LINA_FORGE_SYNC_SIGN_IN=<user>:<password>` signs the copy to an outside Git host in, so the password no longer has to stand in the `--forge-sync` address

### Fixed

- git no longer gets the password of a Git address as an argument, where other users of the same machine could read it. If yours stands in `--forge-sync`, move it to `LINA_FORGE_SYNC_SIGN_IN` and replace it at the outside host; until then `serve` says at start that its own arguments still show it
