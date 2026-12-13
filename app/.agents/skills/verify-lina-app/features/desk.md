# Desk

Find a file in the Desk and follow it to the work that produced it. A direct link reveals the file in its folder.

## Platforms

- `web` shipped on wide and phone screens.
- `mac` planned.
- `iphone` planned.

## Intended behavior

- A direct link opens the folders that contain the file. Closing the preview leaves those folders open.
- Search finds file names, file contents and Brain pages. Each result includes its repository and path.
- A file shows its draft or final status, related work, runs and citing Brain pages. It links to tools that can read it and checks access again when opening a tool.
- Selecting a result from a goal or linked to-do opens that run's file. The original file links back to the same work.
- A file with no preview shows its name, size and reason. Retry requests the file again when its address is missing or the read fails.
- When the download service reports an expired address, Retry requests a new one. A refused address or an unexplained 403 stops the download without requesting another address. A refused app token returns the user to sign-in.

## Sub-features

- `inbox` opens a PDF.
- `folders` reveals a nested text file.
- `retry` reads a large file again.
- `context` finds a contract and follows its links to a Brain page, a goal and a linked to-do.

## How to get to it (user POV)

Choose Desk in the sidebar or follow a file link under `#/desk/`.

## Driving it with verify.mjs

Preconditions: `verify.mjs doctor` reports a healthy synthetic instance.

Run `node .agents/skills/verify-lina-app/scripts/verify.mjs drive desk`.

- **Inbox.** Select `quote.pdf` and check that a page appears.
- **Folders.** Open `#/desk/studio/notes/mix/take-1.txt`. Check for `vocal -3 dB`. Close the preview and check that `take-1.txt` remains visible.
- **Retry.** Open `media` and select `session.wav`. Retry and check that the missing address message returns.
- **Context.** Search for `Backup schedule` to find `brain/client.md`. Search for `contract.pdf` and distinguish `home` from `inbox`. Open `inbox/G3/contract.pdf`, check its final mark and follow the link to the citing page. From the file, visit the goal and the linked to-do in turn. In each detail, select the second result and follow its original file link back to the inbox PDF.

## Gotchas

The synthetic audio file has a size but no address. Use a playable file to check the waveform.

## Not goals

This drive does not edit files, restore versions or change access. The file view tests cover a tool losing read access after its link appears.
