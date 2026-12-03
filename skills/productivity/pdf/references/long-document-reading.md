# Long-document PDF reading

Read long PDFs in sized page ranges tracked in an on-disk ledger file so read caps and context compaction never skip pages. Use this procedure whenever a PDF exceeds the `read_file` limits or spans more than a few dozen pages.

## Measured limits

Every threshold below matches the current codebase behavior.

| Limit | Measured value | Source | Operational effect |
|---|---|---|---|
| `read_file` character budget | 100,000 chars per call (2,000-line cap) | `tools/file_tools.py` (`_DEFAULT_MAX_READ_CHARS`, `file_read_max_chars`) | Oversized reads trim on a line boundary and return `next_offset`. |
| `terminal` output budget | 50,000 chars per call (default `tool_output.max_bytes`) | `tools/tool_output_limits.py` (`DEFAULT_MAX_BYTES`), applied by `tools/terminal_tool_result.py` (`_truncate_head_tail`) | Longer stdout keeps its head and tail and drops the middle, so range text always goes to a file first. |
| `read_file` document size cap | 50 MiB (52,428,800 bytes) | `tools/read_extract.py` (`MAX_DOCUMENT_BYTES`, `MAX_ANYDOC_BYTES`) | `read_file` loads the whole file before slicing; PDFs over 50 MiB fail `read_file` and require `scripts/extract_pymupdf.py` via `terminal`. |
| Context compaction threshold | 50% of input window (75% floor below 512,000 tokens) | `agent/context_compressor.py` (`threshold_percent`, `_SMALL_CTX_WINDOW_LIMIT`, `_SMALL_CTX_THRESHOLD_PERCENT`) | Older tool outputs are summarized and dropped once usage crosses the threshold, so reading state must live in a ledger file on disk. |
| Range delegation cutoff | Above 4 ranges (5 or more) | Procedure rule; `tools/delegate_tool_config.py` (`max_concurrent_children`, default 10) | Read 1 to 4 ranges sequentially in the current session. Delegate 5 or more ranges across `delegate_task` workers. |

## Prerequisites

- Set `"$PY"` using the `pymupdf` side-environment setup block in `references/ocr-extraction.md`.
- Use `terminal` to run `scripts/extract_pymupdf.py`, `write_file` and `patch` to maintain the ledger, `read_file` to inspect the ledger or redirected range text files, and `delegate_task` when a document splits into 5 or more ranges.
- Route scanned or image-only pages to `references/ocr-extraction.md` or export them with `scripts/pdf_page_image.py` for `vision_analyze`.

## Procedure

1. **Check metadata and file size.** Run `"$PY" scripts/extract_pymupdf.py document.pdf --metadata` with `terminal` to get the exact page count without extracting full text. If the file may be password-protected, check with `scripts/pdf_read.py document.pdf --meta` and decrypt first with `scripts/pdf_secure.py --decrypt`.
2. **Sample density and size each range.** Extract 3 spaced pages near the start, middle, and end with `"$PY" scripts/extract_pymupdf.py document.pdf --pages {index}`. Compute the average characters per page. Divide a target budget of 60,000 to 80,000 characters by that average so each range stays safely under the 100,000-character `read_file` budget. Range text never goes through `terminal` stdout, whose 50,000-character cap is smaller. Round down to a clean page count per range (usually 20 to 30 pages for normal prose, or 10 to 15 pages for dense tables and multi-column layouts).
3. **Map 1-based pages to 0-based `--pages` flags.** Write every range and citation in the ledger as 1-based (`1-30`), matching the `--- Page N/TOTAL ---` headers that `scripts/extract_pymupdf.py` prints. Pass 0-based inclusive indices to `scripts/extract_pymupdf.py --pages START-END` (`0-29` for pages 1 to 30).
4. **Create the ledger before reading range 1.** Use `write_file` to create a workspace ledger file (for example, `document-ledger.md`) containing the document metadata, range sizing math, an empty `Covered` section, every planned range under `Next`, and an empty `Missing` section.
5. **Run ranges sequentially or delegate above 4 ranges.**
   - **1 to 4 ranges.** Extract each range to a local text file with `"$PY" scripts/extract_pymupdf.py document.pdf --pages START-END > range-START-END.txt` via `terminal`, then read that file with `read_file`. If a range approaches 100,000 characters, split it in half and log the unread half in `Missing`.
   - **5 or more ranges.** Call `delegate_task` with one task per range in `tasks`, batching into waves if the range count exceeds `delegation.max_concurrent_children` (default 10). Give every worker a self-contained `goal` and `context` with the PDF path, the `"$PY"` interpreter path, its 1-based range and 0-based `--pages` flag, the questions to answer, and a requirement to cite page numbers (`p. N`) and report any blank, scanned, or truncated pages. Keep the parent as the sole writer to the ledger file.
6. **Update the ledger after every range or wave.** Use `patch` to move finished ranges from `Next` to `Covered` with extracted character counts and page-anchored notes. Record any blank or scanned pages, extraction errors, or split remainder ranges under `Missing` with exact 1-based page numbers and the follow-up action.
7. **Resume from the ledger after compaction.** If context compaction triggers at 50% of the window (or 75% below 512,000 tokens), call `read_file` on the ledger file before running any more extraction. Continue from the first item in `Next` and clear every item in `Missing`. Do not re-read ranges already in `Covered` unless a specific citation needs confirmation.
8. **Verify full coverage before synthesizing.** Confirm that `Next` is empty, every item in `Missing` is resolved or explicitly noted as unavailable, and every page from `1` through `TOTAL` is accounted for. Cite exact page anchors from the ledger in the final output.

## Ledger file format

Keep the ledger in plain Markdown so `read_file` and `patch` stay small and reliable across compaction. Include four parts in this order:

- **Header metadata.** Record the source path, file size, total page count, sampled characters per page, target range budget, pages per range, total range count, and an indexing reminder (`ledger 1-based, --pages 0-based`).
- **`## Covered`.** List completed ranges with 1-based span, `--pages` flag used, character count, and concise findings anchored to exact page numbers (`p. 14`).
- **`## Next`.** List unread ranges in ascending page order, each with its 1-based span and `--pages` flag.
- **`## Missing`.** List any pages or sub-ranges that still lack verified text. Common entries are scanned or image-only pages (route to `references/ocr-extraction.md` or `scripts/pdf_page_image.py` with `vision_analyze`), extraction failures, and dense ranges split after exceeding 100,000 characters.

## Worked example for a 300-page PDF

Suppose you need to analyze `annual-report-300p.pdf` (18.4 MiB, 300 pages).

1. **Metadata check.**
   ```bash
   "$PY" scripts/extract_pymupdf.py annual-report-300p.pdf --metadata
   ```
   Output reports `"pages": 300`. The file is under the 50 MiB conversion cap, but 300 pages will exceed the 100,000-character `read_file` budget several times over.

2. **Density sample and range plan.**
   Sample pages 1, 150, and 290 using 0-based indices (`--pages 0`, `--pages 149`, `--pages 289`). Measured lengths are 2,400, 2,900, and 2,500 characters (average 2,600 characters per page). Targeting 75,000 characters per range gives `75,000 / 2,600 = 28.8`, rounded to 30 pages per range (~78,000 characters expected). That produces 10 ranges (`1-30` through `271-300`, flags `--pages 0-29` through `--pages 270-299`).

3. **Page-anchored extraction command (range 1).**
   ```bash
   "$PY" scripts/extract_pymupdf.py annual-report-300p.pdf --pages 0-29 > range-1-30.txt
   ```
   Output begins each page with `--- Page 1/300 ---`, `--- Page 2/300 ---`, and so on through `--- Page 30/300 ---`.

4. **Delegation plan.**
   Because 10 ranges exceeds 4 ranges, delegate in two waves of 5 tasks (or one wave of 10 within the default `max_concurrent_children` limit of 10).

5. **Mid-run ledger (`annual-report-300p-ledger.md`) after wave 1.**
   ```markdown
   # Reading ledger: annual-report-300p.pdf

   - Source: `annual-report-300p.pdf`
   - File size: 18.4 MiB
   - Total pages: 300
   - Sampled density: 2,600 chars/page (pages 1, 150, 290)
   - Target budget: 75,000 chars/range (cap 100,000)
   - Plan: 10 ranges of 30 pages (delegated in 2 waves of 5)
   - Indexing: ledger uses 1-based pages; `extract_pymupdf.py --pages` uses 0-based inclusive indices

   ## Covered

   - `1-30` (`--pages 0-29`, 74,200 chars): Executive letter (p. 2-5), revenue summary $4.2B (+9% YoY, p. 8), segment breakdown (p. 14-27).
   - `31-60` (`--pages 30-59`, 79,100 chars): Operating risk factors (p. 32-44), supply-chain concentration disclosures (p. 47-55).
   - `61-90` (`--pages 60-89`, 68,400 chars): Regional margin tables (p. 62-73), capital expenditure schedule (p. 76-88). Pages 74-75 returned blank text layers and are logged under Missing.
   - `91-120` (`--pages 90-119`, 81,600 chars): Consolidated income statement (p. 94), balance sheet (p. 96), cash flows (p. 98-101), notes 1-6 (p. 102-120).
   - `121-135` (`--pages 120-134`, 56,900 chars): First half of range 5 after full `121-150` reached 112,300 chars. Notes 7-11 on debt maturities (p. 122-135). Remaining pages 136-150 are logged under Missing.

   ## Next

   - `151-180` (`--pages 150-179`): wave 2
   - `181-210` (`--pages 180-209`): wave 2
   - `211-240` (`--pages 210-239`): wave 2
   - `241-270` (`--pages 240-269`): wave 2
   - `271-300` (`--pages 270-299`): wave 2

   ## Missing

   - `74-75`: Blank text layer (scanned charts). Export PNGs with `scripts/pdf_page_image.py annual-report-300p.pdf --pages 74-75 --dpi 200 --out-dir charts/` and inspect with `vision_analyze`, or run OCR via `references/ocr-extraction.md`.
   - `136-150` (`--pages 135-149`): Unread second half of dense range 5 (original `121-150` exceeded 100,000 chars). Extract as its own range in wave 2.
   ```

After compaction, reading `annual-report-300p-ledger.md` shows immediately that pages 1-73 and 76-135 are covered, pages 74-75 need visual or OCR recovery, pages 136-150 need a smaller extraction, and pages 151-300 remain in `Next`.

## Pitfalls

- **Off-by-one `--pages` flags.** `scripts/extract_pymupdf.py --pages` is 0-indexed (`0-29` extracts pages 1 to 30), while its `--- Page N/TOTAL ---` headers, `scripts/pdf_read.py`, and `scripts/pdf_split.py` are 1-indexed. Always write both forms in the ledger.
- **Missing anchors with `--markdown`.** Default plain-text mode in `scripts/extract_pymupdf.py` prints `--- Page N/TOTAL ---` before every page. `--markdown` omits those headers, so use default plain text when exact page citations matter.
- **Silent `terminal` truncation.** `terminal` keeps only the head and tail of output over 50,000 characters by default, so a range printed to stdout loses its middle without an error. Always redirect range text to a file and read it with `read_file`; split a range that approaches 100,000 characters.
- **Blank text under a page header.** An empty body after `--- Page N/TOTAL ---` usually indicates a scanned image or figure, not an empty page. Log the page under `Missing` instead of skipping it.
- **Concurrent ledger edits.** Never let parallel `delegate_task` workers write to the same ledger file. Collect their summaries in the parent and update the ledger in one pass per wave.
