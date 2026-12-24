# Review documentation changes offline

Run the viewer from the repository root with Git and Bun 1.4.5. It uses Bun's built-in Markdown renderer. It reads local revisions and writes static files to a new directory.

```sh
bun scripts/docs-viewer/build.mjs
```

Open `docs-viewer/index.html` in a browser. Search by path, file name, or title. Paired editions open in Korean. Use **English** for the other edition and **Markdown** for the source. Use **문단 링크** to copy a passage link into the conversation. The recipient needs access to the same output. A link to an unchanged passage survives insertions above it. Identical passages use their order within the document. A link to a comparison follows its edit by the old and new text, also when a neighbouring edit joins it. Repeated text is told apart by its place in the base, except for an added passage whose text was unique when its link was copied: that link can open a later edit that adds the same text. The link reports a missing target when no edit holds that text. A joined edit has one link, which follows its longest old and its longest new passage. If those belong to two edits, the link reports a missing target once either is withdrawn or reworded, even while the other remains.

## Compare versions

```sh
bun scripts/docs-viewer/build.mjs --base HEAD --compare worktree --out local-edits
bun scripts/docs-viewer/build.mjs --base HEAD~2 --compare HEAD~1 --current HEAD --out history
```

`--base` and `--current` default to `HEAD`. `--compare` defaults to the base. `worktree` reads tracked edits and staged additions. Stage a new document before comparing it. The viewer shows a move as a removal and an addition.

Choose **바뀐 문서** to filter the tree. Open a change count to compare just the affected passages. **기준**, **검토안**, and **현재** show the base, review, and current versions. The viewer checks whether applying the edit would leave the current text unchanged, even after unrelated edits. It marks uncertain results **확인 필요**. This checks the text at the selected revision. It does not query pull requests.

## Supply a review set

Use `--input` with a local JSON file. The following command creates an example for the documentation map and writes a separate site.

```sh
bun -e '
const path = "docs/README.md";
const base = Bun.spawnSync(["git", "show", "HEAD:" + path]).stdout.toString();
const sha256 = new Bun.CryptoHasher("sha256").update(base).digest("hex");
const text = base + "\nSee the development guide.\n";
console.log(JSON.stringify({paths: [path], reviews: [{path, sha256, text, group: "Navigation"}]}));
' > review.json
bun scripts/docs-viewer/build.mjs --input review.json --out review-site
```

| Field | Meaning |
| --- | --- |
| `paths` | Exact list of tracked Markdown paths to include. Defaults to tracked Markdown under `docs/` across the selected revisions. |
| `reviews` | Each entry supplies `path`, the base file's `sha256`, and the complete replacement `text`. It overrides the comparison for that path. Assign the same `group` to show related changes together. An optional `scope` such as `terms` adds a document filter at `index.html?scope=terms`. |
| `translations` | Each entry supplies `path`, `sha256` of the exact English edition, and Korean Markdown in `text`. Supply one entry per distinct source digest. |
| `aliases` | Map a selected path to a unique HTML file name to preserve an existing URL. |
| `notes` | Explicit supplementary pages with `path`, `file`, and `text`. Their contents appear in the output. |

Use lowercase SHA-256 hex over the UTF-8 file bytes, including the final newline. For a curated comparison, supply `hunks` on a review. Each item has one-based `oldStart` and `newStart` lines, exact `before` and `after` excerpts, and an optional `group`. Use an empty string for an absent side. The excerpts must cover every edit in order, including changes to indentation.

Keep the input and output outside version control. The output includes all selected editions and their source text. External references and excluded files appear as text. Diagrams appear as code. The viewer runs no translation service and makes no browser requests to external sites.

## Check a review

```sh
bun scripts/docs-viewer/build.mjs --check
bun test scripts/docs-viewer
```

`--check` writes a JSON report to standard output without creating a site. It fails on broken local Markdown references, missing partners for Korean editions, and incompatible heading structures. The report distinguishes missing, stale, invalid, and matched translations. Missing or stale translations leave the English source visible. Run the [documentation map check](README.md#check-the-documentation-map) after changing architecture links.
