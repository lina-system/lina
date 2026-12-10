# Grammars
How a decided placement becomes bytes, and how those bytes are undone.

## Grammar detection & Per-shape insertion
Inspect the destination document and obey its shape (report unknown grammar untouched). Match neighboring entries' exact template, keeping the run's own reading in its designated field rather than promoting it into the body:
- **Reverse-chronological dated log:** insert by the material's own earliest publication/execution date (note if unknown rather than estimating; put received date in a separate field).
- **Numbered section list:** append at end preserving existing numbers, with both claim and graduation condition.
- **Fixed-column table:** match header column count exactly (leave rows with extra fields unplaced rather than widening the table).
- **Free prose:** insert inside the map-designated subject section (never append at EOF).

## Correction & Revert protocol
- **Correction:** rewrite the falsified span in place keeping surviving evidence underneath; zero strikethrough, edit markers, parentheticals, or date stamps. Reversibility uses recorded pre-edit SHA-256 hashes (`sha256sum`, `shasum -a 256`, `Get-FileHash`) + VCS discard or pre-edit backup restore.

## Confidence floor
Computed from candidate spread, rule provenance, and shape fit: write ONLY when the winning candidate quotes a map rule AND either no rival survived or every rival is rejected by a quotable rule. Below floor, report unplaced with >=2 rejected candidates and reasons.

## Result block
Include all four fields every run (write empty ones explicitly):
- **Touched:** destination files + pre-edit SHA-256.
- **Placed:** claims, destinations, quoted rules.
- **Unplaced:** claims, rejected candidates, reasons.
- **Created:** new files + reason no existing tier fits.
