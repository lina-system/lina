# Desk

Open a file under an area or in the inbox. A direct link reveals the file in its folder.

## Platforms

- `web` shipped on wide and phone screens.
- `mac` planned.
- `iphone` planned.

## Intended behavior

- A direct link opens the folders that contain the file. Closing the preview leaves those folders open.
- A file with no preview shows its name, size and reason. Retry requests the file again when its address is missing or the read fails.
- When the download service reports an expired address, Retry requests a new one. A refused address or an unexplained 403 stops the download without requesting another address. A refused app token returns the user to sign-in.

## Sub-features

- `inbox` opens a PDF.
- `folders` reveals a nested text file.
- `retry` reads a large file again.

## How to get to it (user POV)

Choose Desk in the sidebar or follow a file link under `#/desk/`.

## Driving it with verify.mjs

Preconditions: `verify.mjs doctor` reports a healthy synthetic instance.

Run `node .agents/skills/verify-lina-app/scripts/verify.mjs drive desk`.

- **Inbox.** Select `quote.pdf` and check that a page appears.
- **Folders.** Open `#/desk/studio/notes/mix/take-1.txt`. Check for `vocal -3 dB`. Close the preview and check that `take-1.txt` remains visible.
- **Retry.** Open `media` and select `session.wav`. Retry and check that the missing address message returns.

## Gotchas

The synthetic audio file has a size but no address. Use a playable file to check the waveform.

## Not goals

This drive does not edit files or restore versions.
