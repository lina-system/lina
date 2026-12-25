### Added

- `LINA_FORGE_SIGN_IN=<user>:<password>` signs `serve`, `storage backup` and `storage check` in to the host in `--forge`, and `LINA_FORGE_SYNC_SIGN_IN` the copy to an outside Git host in `--forge-sync`, so the password no longer has to stand in the address

### Changed

- An `http` or `https` address with an `@` after its host is refused in `--forge` and `--forge-sync`: percent-encode a password in it, and write an `@` of the path as `%40`. So is one with a user name and no password, which may be a token: use the variable

### Fixed

- git no longer gets the password of a Git address as an argument, where other users of the same machine could read it, and neither does a backup the core starts. If yours stands in `--forge` or `--forge-sync`, move it to the variable and replace it at the host; until then the command says that its own arguments still show it
