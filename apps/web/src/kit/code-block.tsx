// A code block in a reply. Adapted from AI Elements' CodeBlock (vercel/ai-elements, Apache-2.0,
// LICENSES/ai-elements-NOTICE.txt): the language, a copy button and line numbers, without the highlighter; the line
// numbers are drawn by chat.css, so they are never part of the text that is copied or selected (docs/licenses.md).
// The number column is as wide as the last line's number (`--code-digits`).
import { useState } from "preact/hooks";
import { CODE_WORD } from "../../../client/src/words";

export function CodeBlock({ lang, lines }: { lang: string; lines: readonly string[] }) {
  const [copied, setCopied] = useState(false);
  const copy = () => void navigator.clipboard?.writeText(lines.join("\n")).then(() => { setCopied(true); window.setTimeout(() => setCopied(false), 1500); });
  return (
    <div class="code-block" data-testid="code-block" style={{ "--code-digits": String(lines.length).length }}>
      <div class="code-head">
        <span class="code-lang">{lang}</span>
        <button type="button" class="code-copy" onClick={copy}>{copied ? CODE_WORD.copied : CODE_WORD.copyCode}</button>
      </div>
      <pre class="md-code"><code>{lines.map((line, i) => <span key={i} class="code-line">{line}{i < lines.length - 1 ? "\n" : null}</span>)}</code></pre>
    </div>
  );
}
