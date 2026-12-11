// A code block in a reply. Adapted from AI Elements' CodeBlock (vercel/ai-elements, Apache-2.0,
// LICENSES/ai-elements-NOTICE.txt): the language, a copy button and line numbers, without the highlighter; the line
// numbers are drawn by chat.css, so they are never part of the text that is copied or selected (docs/licenses.md).
import { useState } from "preact/hooks";
import { CODE_WORD } from "../words";

export function CodeBlock({ lang, lines }: { lang: string; lines: readonly string[] }) {
  const [copied, setCopied] = useState(false);
  const copy = () => void navigator.clipboard?.writeText(lines.join("\n")).then(() => { setCopied(true); window.setTimeout(() => setCopied(false), 1500); });
  return (
    <div class="code-block" data-testid="code-block">
      <div class="code-head">
        <span class="code-lang">{lang}</span>
        <button type="button" class="code-copy" aria-label={copied ? CODE_WORD.copied : CODE_WORD.copy} onClick={copy}>
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">{copied ? <path d="m5 12 5 5 9-10" /> : <><rect x="9" y="9" width="11" height="11" rx="2" /><path d="M5 15V5a2 2 0 0 1 2-2h10" /></>}</svg>
        </button>
      </div>
      <pre class="md-code"><code>{lines.map((line, i) => <span key={i} class="code-line">{line}{i < lines.length - 1 ? "\n" : null}</span>)}</code></pre>
    </div>
  );
}
