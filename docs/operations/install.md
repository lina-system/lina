# Install and upgrade

## Install

One command installs a LINA server on one Linux machine (x86_64 or arm64) from the newest release, first run included:

```sh
curl -fsSL https://raw.githubusercontent.com/lina-system/lina/main/deploy/server/install.sh | bash
```

`main` holds releases, so the script there matches the newest release. You need Docker with its Compose plugin, `git`,
`curl`, a systemd user session, and a Magpie model gateway: its address and a key. LINA requires a Magpie gateway
because it uses Magpie's quota, usage, and account endpoints and `<provider>/<id>` model names, not an arbitrary
OpenAI-compatible gateway. If something is missing, the command names everything missing at once and changes nothing.

### What the command does

It downloads `lina-server-<version>-linux-<arch>.tar.gz` and `SHA256SUMS` from the release, checks the archive against
the sums, checks its build attestation when `gh` is on the machine (and says so when it is not), unpacks it into
`~/lina-server`, and runs the `install.sh` from the archive. That script sets the server up
in steps. Each step looks at what is already there and acts only when it is not:

| Step | What it does | Skipped when |
| --- | --- | --- |
| Settings | Asks for what it lacks and writes `~/lina-server/env` (mode 600) with the listen address, the app token, the store passwords, the gateway address and key, and an empty `LINA_SERVE_FLAGS` line. | `~/lina-server/env` exists. The file is never rewritten. |
| Store | Starts Postgres with pgvector from `store/compose.yaml` (Compose project `lina-server`, volume `lina-server-pgdata`). The first start creates the app's login role, the schemas, and row-level security. | The store's database container is running and healthy. |
| Tables | Runs `lina-core migrate`. | No migration is pending. |
| Agent and person | Creates the agent `lina` with your model and time zone, and you as the person. | The agent `lina` exists, and the person has an agent (`lina-core person show`). Each half is looked at on its own. |
| Service | Installs `~/.config/systemd/user/lina-server.service`, enables and starts it, and turns on lingering so it runs without a login. | The installed unit equals the archive's and is enabled and active. |
| First message | Sends one message to LINA and prints the answer. | The conversation with `lina` already holds an answer. A first message that failed is sent again. |

It ends by saying whether anything changed, then prints the address of the app, where the app token is, how to join
a node ([docs/core/nodes.md](../core/nodes.md)), and as its last line how to register your own device (below). It never
asks for a Tailscale sign-in or a device name. A second run on an installed server changes nothing and says so, unless
there is a newer release: then it [upgrades](#upgrade).

The command stops, with one line and no partial work, when the machine is not Linux x86_64 or arm64, when
`~/lina-server` holds a newer version than the archive, and when it finds an install this command did not make: a
`lina-server-pgdata` volume without `~/lina-server/env`, or a `~/lina-server/lina-core` with neither `env` nor
`install.sh` beside it. A run cut short is not such an install: run the command again and it goes on from the step it
stopped at. It also stops while another run of it, or a restore, is at work: the lock is `~/.lina-server.lock`.

### Giving the inputs without prompts

On a terminal, the command asks for what it needs. Without one, it stops and names what is missing. Give the inputs
as flags, and the gateway key in the environment (never as a flag, because flags show in the process list):

```sh
export MAGPIE_API_KEY=<key>
curl -fsSL https://raw.githubusercontent.com/lina-system/lina/main/deploy/server/install.sh \
  | bash -s -- --gateway <gateway url>/v1 --model <provider>/<id> --name <your name>
```

The model is a `<provider>/<id>` name your gateway lists. The time zone is read from the machine. `--from <folder>`
takes the archive and `SHA256SUMS` from a folder you downloaded them to, instead of the release page. Use it when the
installer cannot reach GitHub: it gives up when the release look-up takes 30 seconds or a download stands still for a
minute, and says so.

### Where things live

Everything is in `~/lina-server`, which is also `LINA_HOME`:

| Path | What it is |
| --- | --- |
| `env` | The settings the service reads. Keep it private: it holds the app token, the store passwords, and the gateway key. |
| `lina-core`, `lina-node`, `lina-telegram`, `lina-agent-runtime` | The binaries of the archive. |
| `apps/` | The web app's build, which `lina-core` serves. |
| `backups/` | One folder per [upgrade](#upgrade): the backup taken before it, the programs it replaced and the script that goes back. |
| `skills/`, `store/`, `licenses/` | The skills shipped with Themis, the store's Compose file and first-start script, and the licence files. |
| `repos/` | The bare Git repositories of Forge. The core makes `inbox` as it starts and a Desk area's repository on the first write into it. The Brain's `brain` repository is optional: the core makes it for the first correction of an area page, or run `git init --bare ~/lina-server/repos/brain.git` to turn the Brain on before that. One that is lost [is not made again](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/storage.md#current-storage-layout). |

The store's data is in the Docker volume `lina-server-pgdata`.

### The app and its address

`lina-core` serves the web app under `/app/` on its own listener, so no web server is needed. The service listens on
`127.0.0.1:8642`. To change the address, edit `LINA_LISTEN` in `~/lina-server/env`, then run
`systemctl --user restart lina-server`. Open `<address>/app/`; the app asks for `LINA_APP_TOKEN` once.

Settings, approvals and other owner-only changes are taken only from your own devices on a Tailscale network
([owner client gate](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/README.md#owner-client-gate)), so a new install refuses them until you name your devices.
To name your devices, or to give `lina-core serve` any other flag, put the flags on the `LINA_SERVE_FLAGS` line of
`~/lina-server/env` and restart the service:

```sh
LINA_SERVE_FLAGS=--owner-login <your Tailscale login> --owner-devices <device,device>
```

Name only devices you hold, never the server itself. The core believes `tailscale serve` when `tailscaled` runs as root
and the core does not. Otherwise add `--local-proxy <the user id tailscaled runs as>`. When `tailscaled` is a system
service, `ps -o uid= -p "$(systemctl show -p MainPID --value tailscaled)"` prints that id. Do not look it up by program
name: a Tailscale SSH session can run a `tailscaled` process as the user who signed in. If the core runs as the same
user as the service, any command an agent runs can then act as your device
([owner client gate](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/README.md#owner-client-gate)). Without the flag, owner-only changes from the app answer `403`.
Use Tailscale 1.98 or later, and do not make the user that runs the core the Tailscale operator: a command an agent runs
could then reach the core through `tailscaled`.

The install command never rewrites `env`, so the line stays through later runs.

Files above 8 MiB go to the large-file store instead of Git. To move that limit, add `--large-files-threshold <bytes>` to
the same line, from `1048576` (1 MiB) to `14680064` (14 MiB). The core does not start with another value and says so in its
log (`journalctl --user -u lina-server`). The app, `lina-telegram` and `lina-node` read the value from the core, and files saved
earlier stay readable ([large-file threshold](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/storage.md#large-file-threshold)). Clients from before this setting always
split at 8 MiB, so upgrade every `lina-node` and `lina-telegram` before you change the value.

## Back up and recover

Turn daily backups on, with a folder on another disk if you can:

```sh
(export $(grep -E '^LINA_STORE_DSN=' ~/lina-server/env); ./lina-core storage schedule /mnt/backup/lina)
```

The store of an install made by the install command runs in Docker, so also add `--store-container lina-server-db-1` to
`LINA_SERVE_FLAGS` in `~/lina-server/env` and restart `lina-server`. The first backup starts within a minute. If one fails,
LINA opens a to-do. A set holds `env` with its passwords, so treat the folder as you treat the server.

Recovery needs the backup folder, a `lina-core` of the same release or a newer one, `git`, and PostgreSQL with pgvector. It
needs no app and no account:

1. Start an empty store and choose an empty `LINA_HOME`. The set's `files/env` has the old settings and
   `files/store/compose.yaml` the store's container.
2. Set `LINA_HOME`, `LINA_STORE_OWNER_DSN` and `LINA_STORE_DSN` for the new server, then run:

   ```sh
   lina-core storage list /mnt/backup/lina
   lina-core storage restore /mnt/backup/lina <date> --forge "file://$LINA_HOME/repos/{repo}.git" | tee restore.log
   echo "exit ${PIPESTATUS[0]}"
   lina-core storage check --forge "file://$LINA_HOME/repos/{repo}.git"
   ```

   Add `--store-container <name>` when the machine has no PostgreSQL tools, and always when the backup was taken with it.
   `pg_restore` reads no dump of a newer `pg_dump`, so a set taken with this machine's tools needs tools of that version
   or a newer one.
3. Keep `restore.log` as the evidence. It names the tables, rows, grants, repositories and files that were compared, each
   repository's head, the withdrawals applied and the time they are known through. Both commands must exit `0`. It reads
   like this:

   ```text
   database: 186 tables and 342 rows, each table as in the set
   rights: 2 roles and 3681 grants and rules, as in the set
   repository inbox: 1 refs, as in the set
   repository brain: 1 refs, as in the set
   files: 11 of 612751058 bytes, each as the backup read it
   withdrawals since the backup: 0 forgotten, 0 exclusions, 1 rooms left out, 0 access revoked, known through 2026-12-23 16:49:22 UTC
   head inbox 328f20173aab88f5869d3820b04a40a079868402
   head brain 4649008536ea8c40cc078b76f77f185fa5de99b2
   references: every other one has its commit or file
   restored: /mnt/backup/lina/2026-12-23 of 2026-12-23T16:49:11.317670Z into the store lina and /srv/lina-server
   ```

   A list of settings to look at again follows, because they are those of the day of the backup: spending allowances and
   limits, nodes with `--os-only`, tool servers in `mcp.json`, messenger, mail and calendar reading, outside messages,
   routines and goals, notices, World and each agent's self refiner.

   If the list shows an earlier set of that day, such as `<date>.1`, it has something that the later one lacks: restore it
   by that name, or copy what is missing from it.

   A damaged or missing file ends the restore with exit `1` and a line that names it, and the store stays closed. Choose
   another day of `storage list`, or put the file back and run the same command again.

   All sets of a folder share one `withdrawals.json`, so another day does not help when that file is the problem. If it is
   gone for good and the old store does not answer, `--missing-withdrawals accept` opens the set without it. If it is damaged
   or another installation's, move it out of the folder first and keep it. What you made LINA forget, left out
   or revoked after that backup, such as a room or a lost phone, may then be back: forget it, leave it out or revoke it
   again. If you told LINA after that backup not to keep a detail, it may keep it. If you told it that it may keep a detail again,
   it may still refuse. Tell it again.
4. Put the store passwords you chose into `$LINA_HOME/env`, because the restored file has the old ones. Check the owner
   devices in `LINA_SERVE_FLAGS` and `LINA_APP_TOKEN` there too: a device you took off the line, or a token you changed after
   the backup, is back. Check `mcp.json` in `$LINA_HOME` too: a tool server you took out of it after the backup is back, and
   signed in.

   Change `LINA_SERVE_FLAGS` before the first start in these two cases, both at once if you have both:
   - You switched the screen summaries off after the backup: that source is on again, so take `--screen-summaries` out.
   - You put a question on hold after the backup: it is not on hold any more and can be answered with its recommendation
     right after the start, so add `--goal-driver off`.

   If you switched an agent's self refiner off after the backup, it is on again: run
   `lina-core agent set <agent> --self-refiner off` before the first start.

   Then start `lina-server`. If you switched World off after the backup, switch it off again first
   ([world.md](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/world.md#world-switch)). That works only on the running server, so a first message that was waiting
   at the backup can go out before it. In the two cases above, switch the source off
   ([capture.md](../core/capture.md#another-tools-screen-summaries)) and put the question on hold, give the flags back
   their old values, and restart.

   If the restore said that approvals need a passkey and the store has none, run `lina-core passkey off`, and later add a
   passkey and turn the check on again. Then open a conversation.
   [Renew](../core/nodes.md#removing-a-node-or-replacing-its-token) each node whose token you replaced after the backup, and
   invite each node that joined after it.
5. When the old server is gone for good, run `lina-core storage backup` once with the same folder and
   `LINA_HOME` set. Until then the new
   server leaves that folder alone and says so in a to-do, so a drill cannot replace the backups of a server in use.

The [restore command](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/storage.md#lina-core-storage-restore) says what each check covers.

## Upgrade

If `LINA_SERVE_FLAGS` in `~/lina-server/env` names no owner device, set both `--owner-login` and `--owner-devices` before
you upgrade, as shown above. Earlier releases took answers to approval requests without them. Now those answers are
refused with `403`, so no approval card can be answered until both are set.

If `tailscaled` does not run as root, or the core does, also add `--local-proxy` as shown above, but only after you stop
the old core in step 1 and before you start the new one: an earlier release does not start with this flag. Remove it if
you go back to one. Without it the new core answers `403` to every owner-only change from the app, answers to approval
requests included.

A goal's write outside its task folder that was approved before the upgrade, and that no run has used yet, stays approved
for one run. To withdraw it, reopen its card from an owner device. A command or tool call of an agent that was approved on
its card also stays approved for that one call, until 24 hours after the answer. A yes to an agent's question about one
named command or tool call has no time limit: whichever device gave it, it stays valid until that call has run once. To
withdraw it, reopen the question from an owner device.

Upgrade a server that the install command made with the same command. It needs no input:

```sh
curl -fsSL https://raw.githubusercontent.com/lina-system/lina/main/deploy/server/install.sh | bash
```

Run it when no conversation turn or worker run is in flight: it stops the server and does not wait for them (#554). It
downloads and checks the new release while the server still runs, then:

1. Stops `lina-server`, so nothing is written during the backup.
2. Takes a backup with the installed release's `lina-core storage backup` into
   `~/lina-server/backups/<UTC time>-from-<old version>/<UTC date>/`: the database and the Forge repositories. A
   whole copy of the old programs, `app/`, `skills/` and `store/` (about 300 MB) goes into `release/` beside it. It
   then reads the files back: the whole dump, and each repository's bundle against the repository. A repository in
   `repos/` that belongs to no area is not in the backup; the command names it, and the upgrade leaves it as it is. **If the backup or the
   copy fails, or a file is empty, cut short or missing, the upgrade stops there** and says what is wrong: the old
   programs and the store are untouched, and a server that was running is started again, also when an earlier run that was killed had stopped it. Only a run
   that is killed or fails after it began to replace the programs, and before the new release is ready to start, leaves
   it stopped until the upgrade is run again. If you start and later stop the server yourself after a run was killed, the
   next run that fails can start it once more. A store that is not
   running cannot be backed up, so the command stops before it stops the server.
3. Prints where the backup is and the command that restores it.
4. Replaces the programs with the new ones, applies the store migrations and starts the server. `env` and your data
   stay as they are.

If a run is cut short or fails after the backup, run the command again. A run that finds the programs half replaced first
puts the old ones back from the backup, then upgrades with a backup of its own. A run that finds only the set-up
unfinished goes on, and prints the same backup and restore command again. If a newer release goes in over one whose set-up
never finished, the command keeps naming the backup of the last release that did finish, also after you went back to the
newer one, and names the newer one after it.

An install cut short before it had a store has nothing to back up; the command says so and goes on. One cut short later,
before its server ever started, is first finished with its own release, then upgraded. A backup leaves out large files
([recovery and forgetting](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/storage.md#recovery-and-forgetting-design)); an upgrade does not touch them. Upgrade
`lina-node` on each node afterwards.

**These backups can hold what you made LINA forget for longer than 30 days.** Only a run of the command that gets to its
end removes the backups of upgrades more than 30 days ago, whether or not it upgraded, and it keeps the one it names at its
end as the way back. An upgrade that has not finished keeps them all, because an older one may hold the last
release that worked. The run that finishes the upgrade then removes them, and the command says so before it starts.
The scheduled backup of #587 will clean this folder too. Until then, run the command again or delete the folder to meet the
30-day deadline.

If the upgrade fails after the backup, or the new release misbehaves, run the printed command:

```sh
bash ~/lina-server/backups/<UTC time>-from-<old version>/restore.sh
```

It stops the server, restores the database, puts back the old programs and service unit, gives the engine's state folder
the name the old release uses ([engine state](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/engine.md#engine-state)), and starts the old release.
If it is cut short, run it again; the install command refuses until it has finished.

**What you made LINA forget, told it not to keep, left out or revoked after the backup stays that way.** The script sets the store in place
aside, puts the old one back and makes sure of this before the server can start. When the old release and the one in place
both keep the [list of withdrawals](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/storage.md#lina-core-storage-withdrawals), the old release applies it.
An old release that does not know exclusions refuses a list that holds one, and the old store then stays closed. Releasing
the detail again does not open it. Releases up to `v0.1.0-alpha.2` cannot apply a list, so there the script compares the two stores and goes back only when nothing was forgotten or
excluded and no room left out since, and the store in place still has every access that the old one gives. Tool servers of an agent,
messengers, mail and calendars that the server reads, accept modes, spending allowances and spending limits count too: one
that you took away, switched off or lowered since stops the way back, and so does a reader whose account or vault item you
changed. One that you added or raised does not.
It also compares them when the old store is from before the old release's own migrations. In either case it closes the
connections to tool servers that you had approved and that were not saved yet at the backup: ask for them again.

If it cannot make sure, it says why, the old store stays closed, and the store and programs in place stay as they were. A
server that was running is started again. That happens when:

- you withdrew, switched off or lowered one of the things named above after the upgrade, or LINA used an approval that you
  had given before it, and the old release cannot repeat that. The script names the kind it found;
- `withdrawals.json` beside the backup is damaged, cannot be brought up to date or belongs to another installation;
- the old store cannot be put back, for example on a full disk. During the restore the disk holds both stores;
- you went back with an older backup in between. The newer one is then refused when it gives access that the older store
  never had, or when what you had withdrawn until then could not be written beside it.

Finish a restore that was cut short before you start one with another backup: that one refuses and names the command.

**All other settings are those of the backup, and no change to them stops the way back.** A routine you paused, a goal you
stopped, World or an agent's self refiner you switched off, a habit you ended, a capture source, a rule for outside messages, notices, a node
you restricted with `--os-only` and the passkey check are as they were at the backup. The script ends with this list, so look
at them again.

What was written to the database after the backup is lost. The Forge repositories stay as they are, with any commit made
since; run `storage check` as in step 4 below to compare them with the database.

### Upgrade by hand

These steps are for an install that the command did not make, and for checking the data around an upgrade
([storage](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/storage.md), [database cutover](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/engine.md#cut-over-a-database),
[core server](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/README.md)). Nothing takes the backup here but you.

1. Confirm no worker run or conversation turn is in flight: check registered nodes with
   `GET /api/lina/nodes` (read-only; it lists nodes and active runs, not chat turns), check open goals with
   `GET /api/lina/goals/items`, and wait until any active conversation turn settles. Then stop `lina-server` so no row
   is written during backup and migration.
2. Back up the database and Forge repositories with `LINA_STORE_OWNER_DSN` set, passing the instance's current `--forge`
   URL, and record a pre-upgrade data report (use a fresh filename each time; `data report` refuses to overwrite an
   existing file):

   ```sh
   ./lina-core storage backup <backup folder> --forge "file://$HOME/lina-server/repos/{repo}.git" --store-container lina-server-db-1
   ./lina-core data report before-<version>.json
   ```

   `--store-container` takes the dump with the `pg_dump` inside the store's container, since the store runs in Docker
   and the machine needs no PostgreSQL tools: `lina-server-db-1` is the container of an install made by the install
   command. A store started with `docker run` as the `v0.0.1-alpha.1.1` README did is `lina-server-db`. Leave the flag
   out only when `pg_dump` of the store's major version is on this machine.

   The `lina-core` of `v0.0.1-alpha.1.1` has no `--store-container`. Upgrading from it, take the backup by hand:

   ```sh
   mkdir -p <backup folder> && docker exec lina-server-db pg_dump -U lina -d lina -Fc > <backup folder>/db.dump
   docker exec -i lina-server-db pg_restore --list < <backup folder>/db.dump > /dev/null && echo dump-ok
   tar -C ~/lina-server -cf <backup folder>/repos.tar repos
   ./lina-core data report before-<version>.json
   ```

   If an earlier `dev` install kept its bare repositories in `~/lina-server/forge` with `LINA_HOME=~/lina-server/home`,
   pass `--forge "file://$HOME/lina-server/forge/{repo}.git"` for the backup above first. Copy the current release
   binaries (`lina-core`, `lina-node`, `lina-telegram`, and `lina-agent-runtime`, named `lina-engine` before the rename), `skills/`, and `apps/` aside before unpacking
   so you can switch back. Then move the bare repositories from `~/lina-server/forge/` to `~/lina-server/repos/`, move
   persistent state (`agents/`, `mcp.json`, `mcp-tokens/`, `person/`, `artifacts/`, `desk/`) from
   `~/lina-server/home/` into `~/lina-server/`, and update `LINA_HOME=~/lina-server` and
   `--forge "file://$HOME/lina-server/repos/{repo}.git"` in your service unit or environment before restarting
   (`lina-core serve` clears `$LINA_HOME/forge` on startup).
3. Clear `~/lina-server/skills` and `~/lina-server/app`, unpack the new `lina-server` archive into `~/lina-server`,
   apply pending migrations, and backfill session lines for any conversation that has none
   yet (`data lines` skips conversations that already have session lines; see
   [Cut over a database](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/engine.md#cut-over-a-database)):

   ```sh
   rm -rf ~/lina-server/skills ~/lina-server/app
   tar -xzf lina-server-<version>-linux-<arch>.tar.gz -C ~/lina-server --strip-components=1
   ./lina-core migrate
   ./lina-core data lines
   ```

   From a release whose archive held `lina-engine`, the engine is now `lina-agent-runtime`. `install.sh` installs a
   service unit that names it; a unit of your own must name `~/lina-server/lina-agent-runtime` in `--engine`. The old
   `lina-engine` file stays where it was until you remove it.

   The one archive holds the web app too, in `~/lina-server/app`. Earlier installs kept it in `~/lina-server/www/app`
   behind their own web server: point that web server at the new folder, or add `--app ~/lina-server/app` to the
   `lina-core serve` command and drop the web server.

4. Compare the database before and after migration and check storage consistency:

   ```sh
   ./lina-core data report after-<version>.json --before before-<version>.json
   ./lina-core data read-back --engine ~/lina-server/lina-agent-runtime
   ./lina-core storage check --forge "file://$HOME/lina-server/repos/{repo}.git"
   ```

   `data report --before` exits `0` only on `only additions` (a reviewed drop migration such as `0204` lists its dropped
   tables under `missing`). Verify any mismatch against the [Psyche migrations](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300/storage/postgres/migrations) for your release. An upgrade that drops the
   constant `memory.bond_kinds.recovery_pace_days`, which nothing read, lists that one column. A store that `migrate`
   took past `0212` lists `public.events` as `rewritten by a migration`: `0212` renames the source of the goals domain's events
   from `work` to `goals`, and the report accepts exactly the rows that migration wrote, with nothing else changed.
   `data read-back` starts the engine from a folder in `TMPDIR` (`/tmp` when unset); where `/tmp` does not allow
   programs to run (`noexec`), the engine never starts and every agent fails with `no_hello`, so run it with
   `TMPDIR=~/lina-server/tmp` (make the folder first). If a check fails unexpectedly, or
   if the new release does not serve as expected, follow [The way back](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/engine.md#the-way-back): stop
   `lina-core`, drop the database, restore `<backup folder>/<UTC date>/db.dump` with
   `pg_restore --create --dbname postgres <backup>` as the owner role (never pass `--no-owner`), with the store's
   container's own tools when the machine has none:

   ```sh
   docker exec lina-server-db-1 dropdb -U lina --force lina
   docker exec -i lina-server-db-1 pg_restore -U lina --create --dbname postgres < <backup folder>/<UTC date>/db.dump
   ```

   A server upgraded from `v0.0.1-alpha.1.1` with the hand backup above has its store in `lina-server-db` and its dump
   in `<backup folder>/db.dump`:

   ```sh
   docker exec lina-server-db dropdb -U lina --force lina
   docker exec -i lina-server-db pg_restore -U lina --create --dbname postgres < <backup folder>/db.dump
   ```

   Then run `./lina-core storage check --forge "file://$HOME/lina-server/repos/{repo}.git"`, put back the previous
   release binaries, `skills/`, and `apps/`, remove `--local-proxy` from `LINA_SERVE_FLAGS` if that release does not know
   it, and start the previous build. A dump taken before store migration `0204` names a
   database role that the migration drops: run `CREATE ROLE honcho NOLOGIN` in the database server before restoring it
   ([docs/store.md](../store.md)). Otherwise start `lina-server` and upgrade `lina-node` and `lina-agent-runtime` on each
   node. A Linux node that does not run from `/usr/local/bin/lina-node` first
   [moves onto the installed layout](#move-a-node-onto-the-installed-layout). Then
   [move memory search to 2,048 dimensions](#move-memory-search-to-2048-dimensions).

### Move a node onto the installed layout

On Linux, `install-node.sh` puts `lina-node` in `/usr/local/bin` and, where
`kernel.apparmor_restrict_unprivileged_userns` is `1`, loads an AppArmor profile for that path only. A node set up
before the script existed may run from a user's folder. Replacing its binary there leaves it without the permission, and
its result checks run without a network. Do not point the profile at that folder: anyone who can write the file would get
the permission. Move the node once instead:

1. Wait until the node has no active run, then stop its service as the user who runs it, for example
   `systemctl --user stop <node service>`.
2. If you loaded a profile for the old path by hand from another file than `/etc/apparmor.d/lina-node`, remove it as
   administrator: `apparmor_parser -R <file>`, then delete the file.
3. Unpack the verified `lina-server` archive into a directory only the administrator can change, and run
   `./install-node.sh install` there as administrator.
4. In the service, change only the program path: `ExecStart=/usr/local/bin/lina-node run`, followed by the arguments it
   had. Keep its user, its `PATH` and its node folder. The node keeps its `state.json`, so it does not join again.
   `lina-agent-runtime` stays where the service's `PATH` finds it.
5. Run `systemctl --user daemon-reload`, start the service, and check its log. It must not say
   `result checks cannot get their private network`.
6. On the server, run `lina-core node probe <name>`. A node that checks results on the host and still lacks the permission
   fails with [`check_network`](../core/nodes.md#proving-a-node).
7. Delete the old `lina-node` file.

### Move memory search to 2,048 dimensions

A new install starts at 2,048 dimensions and needs none of this. An upgraded store keeps searching its 1,024-dimensional
vectors, and `lina-core serve` prints one line at startup that names both indexes. Switch when the server is running and
healthy. Add the gateway's id of the memory embedding model to `~/lina-server/env` as `LINA_EMBEDDING_MODEL=<model id>`
and restart `lina-server`. The gateway must answer 2,048 values for it, and the command sends it every indexed row once. A
new install sets the same line before its first start: without it, memory search uses words alone.

1. Run the command with the store and gateway settings of `~/lina-server/env`:

   ```sh
   (export $(grep -E '^(LINA_STORE|MAGPIE_|LINA_EMBEDDING_)' ~/lina-server/env); ./lina-core reembed)
   ```

   It prints `<n> rows left` before each batch. Search keeps working on the old vectors.
2. If it stops, read the last line, fix the cause and run it again. Finished rows are not sent twice. A line that names
   two vector lengths means the gateway did not answer 2,048 values: nothing was switched.
3. It is done when it prints `0 rows left` and the index search now uses. No restart is needed.

To go back to the previous release after this migration, stop `lina-server`, put back the previous binaries, `skills/`
and `apps/`, remove `--local-proxy` from `LINA_SERVE_FLAGS` if that release does not know it, and start it. Do not restore the dump for this: the store still holds the 1,024-dimensional vectors, without
those of sources deleted or changed since, and the name of their model, which the previous release reads. The previous
release embeds the rows added since in the background. Until it has, search finds those rows by their words. This holds between a release with `memory.embeddings_2048` and the one
before it. For any other migration, follow [The way back](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/engine.md#the-way-back).

After upgrading again, the release finds the rows the previous one embedded and searches the 1,024-dimensional vectors
until you run the command once more. It embeds those rows and switches back.

### Upgrading from `v0.0.1-alpha.1`

The release after `v0.0.1-alpha.1` gives the store, the node program, the token header and some routes the names in
the [module map](../development/modules.md), and nothing answers an old name: the server and its nodes are upgraded together.
[docs/operations/upgrade-domain-names.md](upgrade-domain-names.md) lists what to do once with the steps above: stop the
nodes, back up the store, compare every table's row count before and after, check a live chat, then upgrade each node.

### Moving an older install (`~/lina` and `lina-db`)

Earlier installs (such as `v0.0.1-alpha.1`) used `~/lina` (with `LINA_HOME=~/lina/home` and `~/lina/forge`) and a
database container and volume named `lina-db` (or the volume `lina-store-pgdata` with the old Compose setup), whereas new
installs use `~/lina-server` and `lina-server-pgdata`. Switching container or volume names without moving data creates
an empty database. Choose one path:

- **Keep existing paths and volume.** Keep using `~/lina` and attach your existing volume with the same method that
  created it: with `docker run`, keep `-v lina-db:/var/lib/postgresql/data`; if you started the store with
  the [PostgreSQL Compose file](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/storage/postgres/compose.yaml) (`store/compose.yaml` in the server archive), set `LINA_STORE_VOLUME=lina-store-pgdata`. Do not point that file
  at a `lina-db` volume created by `docker run`, because `compose.yaml` sets `PGDATA=/var/lib/postgresql/data/pgdata`
  and will initialize an empty cluster in that subfolder.
- **Move to `~/lina-server` and `lina-server-pgdata`.** Stop the old server, run
  `./lina-core storage backup <backup folder> --forge "file://$HOME/lina/forge/{repo}.git"`, and start the new Postgres
  container on `lina-server-pgdata`. On the new cluster, create the roles an older dump names and the first-start
  script does not make: `lina_refiner` for a dump taken before store migration `0205`, and `honcho` for one taken
  before `0204` ([docs/store.md](../store.md)). Then drop the empty `lina` database, and restore `db.dump` as the
  owner role (never `--no-owner`):

  ```sh
  psql "postgres://lina:<owner password>@127.0.0.1:54320/postgres" -c "CREATE ROLE lina_refiner NOLOGIN;" # dumps before migration 0205
  psql "postgres://lina:<owner password>@127.0.0.1:54320/postgres" -c "CREATE ROLE honcho NOLOGIN;" # dumps before migration 0204
  psql "postgres://lina:<owner password>@127.0.0.1:54320/postgres" -c "DROP DATABASE lina;"
  pg_restore --create --dbname "postgres://lina:<owner password>@127.0.0.1:54320/postgres" <backup folder>/<UTC date>/db.dump
  ```

  Move the bare Forge repositories from `~/lina/forge/` into `~/lina-server/repos/`, move persistent state
  (`agents/`, `mcp.json`, `mcp-tokens/`, `person/`, `artifacts/`, `desk/`) from `~/lina/home/` into `~/lina-server/`,
  and run Upgrade steps 2 to 4 (`data report`, unpack into `~/lina-server`, `migrate`, `data lines`,
  `data report --before`, `data read-back`, and `storage check`).

The core's other flags and variables (large files, secrets, push, outside channels) are in
[Psyche’s core server guide](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/README.md).
