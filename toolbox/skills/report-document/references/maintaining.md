# Maintaining the report rules

- **What is KP's and what is LINA's.** `korean-protocol/protocol.md` is the skill text of [Korean Protocol](https://github.com/project820/korean-protocol) v0.10.1, taken once. `korean-protocol/source.json` holds the commit, the hash of the file as it was upstream and the hash of the file here. The copy is LINA's to edit: change `sha256` with the file and leave `upstream_sha256`. Everything else in this folder is LINA's. The MIT notice is in `toolbox/NOTICES.md` and `LICENSES/Korean-Protocol-MIT.txt`.
- **What was left out.** KP's HTML and video guides (L3 and L4), its layout examples, lexicon, scripts and installers, and its `NOTICE.md`, which says what the MIT grant covers and names third-party material. The links to them in `protocol.md` lead nowhere here.
- **How an agent reaches it.** The `report_guide` tool answers `SKILL.md` followed by `protocol.md`, in conversations and goal sessions alike. The skill is marked for no model, so no skill list names it. `tools.json` is the definition of both tools: the core compiles it in and the trial sends it.
- **Checks.** The `report` tool refuses a visible body over 8,000 characters. `scripts/check.mjs <body.md>` also checks the frame and measures the endings and words. Both count the text the app shows, by the block rules of `apps/web/src/markdown.tsx`, but not the titles on the fence lines of blocks, and `scripts/length-cases.json` holds them to one count: change all of them together.

## The trial

Run it before the copy is replaced by a later KP tag, and after a change to the rules or to the `report` tool. It makes paid model calls: two reports and two checks for each source file and run, and a few more when the writer reads the guide or is refused for length.

```sh
node toolbox/skills/report-document/scripts/trial.mjs \
  --gateway <base URL, for example https://gateway.example/v1> --key-env <variable that holds the key> \
  --writer <model> --checker <another model> \
  --sources <folder of .md or .txt files> --out <new folder> --runs 2
```

Each source file is written up once with `report` alone (`current`) and once with `report_guide` beside it (`kp`). Both get the tool text and the length limit of this version, so `current` says nothing about versions before them. The checker model gets the source and one report under a number, never the variant, and lists meaning changes and invented items. The sums are in `summary.json`. Two runs of the same variant have differed by five items over three sources and by seven on a single source, so a gap of that size is noise.

The trial sends each source file to the gateway. Use files that may go there.

## Rollback

Revert the change that added `report_guide`. By hand, all of this goes together: `core/src/adapters/tools/report_guide.rs` with its registration in `tools.rs`, its name in `core/src/talk/attempts.rs` and `core/src/talk/run.rs`, the length limit in `core/src/adapters/tools/report/length.rs` (its test compiles in `scripts/length-cases.json`), this folder, its name in `toolbox/kits/code/manifest.yaml`, the KP notice rows, and the names in the tests that list tools and skills. `report` then needs its definition back in `core/src/adapters/tools/report.rs`. Reports already written stay as they are.
