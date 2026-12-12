# Views (`views`)

> Architecture: [Work, knowledge, and client contract](../../ARCHITECTURE.md#work-knowledge-and-client-contract)

A view is a small tool an agent builds for the person from a fixed toolkit and keeps in the Desk: a list to fill in, a choice among files, notes on them, a status filter (`crates/lina-core/src/views.rs`, lina#26). The person opens it in the app and the agent with its `view` tool, and both read and change the same records.

## What is kept, and where

- **Definition.** One file written by the core alone: `<repo>/<goal id>/<view id>/view.json` for a view of a goal, `<repo>/views/<view id>/view.json` otherwise. It names sources, components and actions of the toolkit and nothing else: an unknown component, option, field or action is refused when it is saved, and so is anything that would run or fetch. The id (`view_` and twelve hex digits) stays when the goal's folder moves to another repository.
- **Sources.** What is entered lives in files of its own. A `records` source is a JSON list of records (`<view id>/data/<source>.json`, made by the core, or a file the definition binds). A `files` source lists files that are in the Desk already, read only. A revised definition never writes a source, so an entry stays under a field the view no longer shows.
- **No second store.** A view is Desk files with the Desk's own history. The database keeps only what an agent is allowed (below).

## Versions

Every answer carries a `version` for the definition and for each source. It names the file, by its path and the commit that put it there, and its content, by the forge's version of the bytes ([storage.md](storage.md)). A write names the version its writer read:

- **Conflict.** A source that changed since it was read takes no write. The answer holds the records as they are now and the change that was tried.
- **Another file at the path.** A file removed and made again at the same path is another file, also with the same bytes: an edit from a screen that showed the old one is a conflict.
- **Sent again.** An edit carries an id its sender made once. Sent again after its answer was lost, it writes nothing and is answered with the source as it is now, on the file it was saved to only.
- **Missing.** A source whose file is gone takes no write until the view's agent revises the definition and names a file. The core never binds one by itself.

The file is read, its access asked and the change written under the forge's one lock for writes.

## Who may do what

The definition holds no access rule, so putting back an older definition gives nothing back. Access is asked on every open and every write:

- **An owner device** reads every source and changes records as the definition's `actions` allow. It does not write definitions. Another device with the session token reads, and the view it opens offers it `read` alone.
- **The view's agent** revises and removes its definition. It reads and changes a source only where it is allowed that file.
- **Another agent** has what the owner allowed it for a file, to read or to read and edit, until the owner takes it back. To an agent that may not read a definition the view does not exist.

`permissions.desk_grants` keeps what an agent is allowed on one Desk file (`crates/lina-core/src/permissions/desk.rs`). A row names the commit that put the file at its path, so it holds for that file while its content moves on, and not for another file that takes the path, for a moved file, or for a view made from another. The core adds a row for each file it makes for an agent's view. Besides its rows, an agent reads the files of the goals it keeps.

## Calls

- **App** (`docs/api/goals.yaml`): `GET /desk/views`, `GET /desk/view?id=`, and `POST /desk/view/edit` for one change to one records source, from an owner device.
- **Agent**: the `view` tool with `do` of `make`, `open`, `revise`, `edit`, `reuse`, `remove`, and `guide`, which answers how a definition is written. It is offered in an agent's own conversation and not in a goal's session. `make` and `reuse` put a card in the chat that opens the view; a card keeps the title of its time and opens the view as it is now. `reuse` copies layout, fields and actions into a new view whose sources start empty.
- **Naming a view in a message** (`docs/api/talk.yaml`): a `reference` part with `kind: view` and the view's id, in the conversation of the agent the view belongs to. A goal's item conversation refuses it (`400 view_in_item_talk`).
