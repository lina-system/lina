import { REPORT_WORD } from "../../../client/src/words";

export function BrokenBlock({ kind, error, source }: { kind: string; error: string; source: string }) {
  return (
    <div class="report-block is-broken" role="group" aria-label={REPORT_WORD.blockBroken(kind)} data-testid="report-block-broken">
      <p class="report-block-error">
        {REPORT_WORD.blockBroken(kind)}: {error}
      </p>
      <pre class="md-code">
        <code>{source}</code>
      </pre>
    </div>
  );
}
