# The `transcribe` tool contract

What a program must do to be the transcription kit's `transcribe` tool on a node. The contract holds for any implementation: the program the node's keeper installs and the stand-in the tests use (`../scripts/stand-in.mjs`). `../scripts/check.mjs` checks a program against it, one named case per rule.

## Calling it

- The program is an executable named `transcribe` on the node's `PATH`.
- `transcribe --version` prints one line that starts with `transcribe ` and exits 0. The line names the program's own version, the engine it wraps and the model it loads, so a changed model is a changed version. It needs no GPU and no network. Case: `version`.
- A run calls `transcribe` with no arguments. The brief arrives on standard input, and the program reads it to the end. The current folder is the run's folder.

## Its GPU

- The node gives the run one GPU in `CUDA_VISIBLE_DEVICES` (with `CUDA_DEVICE_ORDER=PCI_BUS_ID`), on a GPU with at least the memory the tool's need states. The program works on that GPU only.
- With `CUDA_VISIBLE_DEVICES` unset or empty the program exits non-zero and leaves no output. It never falls back to the processor. Case: `no-gpu`.

## What it transcribes

- Every audio file under the run's folder, found by walking it and following links: the files of upstream tasks under `after/<task>/` and the large files under `large/`, which are read-only links. An audio file is one ending in `.wav`, `.flac`, `.mp3`, `.m4a`, `.ogg`, `.opus` or `.webm`, in any letter case. Other files are not read. Case: `batch`.
- With no audio file in the folder, it transcribes the short sample its install ships. That is the node's proof run, whose brief is `Transcribe the sample this install ships, and write the text to transcript.txt.` Case: `proof`.
- It reads its model files from its install, never from the network, and sends nothing out during a run. The cases cannot see this; the node's outbound gate holds it.

## What it leaves

- `transcript.txt`: one section per file, in byte order of the file's path relative to the run's folder. A section is a line `## <path>` (`## sample` for the sample), the text on the following lines, and a blank line before the next section.
- `RESULT.md` in the result format of the core (`docs/core/goals.md`): `result: done`, `stands` and `next`, and `artifacts: transcript.txt`.
- Nothing else in the run's folder, and no input file is changed. Case: `batch`.

## When it fails

- A file it cannot read stops the whole run: the program exits non-zero, names the file's path relative to the run's folder on standard error, and leaves neither `transcript.txt` nor `RESULT.md`. With no `RESULT.md` the core records the run as unverified. Case: `bad-file`.

## Checking a program

- `node check.mjs <program>` runs the cases on tone-coded audio, which only the stand-in reads.
- A real program is checked on recorded or synthetic speech: `node check.mjs --cases <folder> --max-wer <rate> --gpu <index> transcribe`, with each `<name>.wav` in the folder beside the words it says in `<name>.txt`.
- Passing these cases proves the contract, not the GPU work. A program that passes with the stand-in's audio says nothing about a model, its memory or its speed.
