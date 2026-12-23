import encodeQR from "qr";
import { useMemo } from "preact/hooks";

// The light margin of four modules that a reader needs to find the code.
const QUIET_ZONE = 4;

/** One horizontal stroke per run of dark modules. */
function strokes(rows: readonly (readonly boolean[])[]): string {
  return rows.map((row, y) => {
    let path = "", end = 0;
    for (let x = 0; x < row.length; x += 1) {
      if (!row[x]) continue;
      const start = x;
      while (row[x + 1]) x += 1;
      path += `${path ? `m${start - end} 0` : `M${start} ${y}.5`}h${x + 1 - start}`;
      end = x + 1;
    }
    return path;
  }).join("");
}

export function QrCode({ text, label }: { text: string; label: string }) {
  const rows = useMemo(() => encodeQR(text, "raw", { border: QUIET_ZONE }), [text]);
  return <svg class="qr-code" role="img" aria-label={label} viewBox={`0 0 ${rows.length} ${rows.length}`}><path d={strokes(rows)} /></svg>;
}
