import type { ComponentChildren, VNode } from "preact";
import { CodeBlock } from "./kit/code-block";
import { W } from "../../client/src/words";

export const Markdown = ({ text }: { text: string }) => <div class="md">{blocks(lines(text))}</div>;
export interface DocRules { fence(info: string, body: readonly string[], key: number): VNode | null; image(image: DocImage, key: number): VNode; gallery(images: readonly VNode[], key: number): VNode; }
export interface DocImage { readonly alt: string; readonly src: string; readonly title: string | null; }
export const docBlocks = (text: string | readonly string[], doc: DocRules): VNode[] => blocks(typeof text === "string" ? lines(text) : text, doc);
const lines = (text: string) => text.replace(/\r\n?/g, "\n").split("\n");

const FENCE = /^ {0,3}(`{3,}|~{3,})(.*)$/, HEADING = /^ {0,3}#{1,6}\s+(.*?)(?:\s+#+)?\s*$/, QUOTE = /^ {0,3}>\s?(.*)$/;
const RULE = /^ {0,3}([-*_])(?:\s*\1){2,}\s*$/, BULLET = /^\s*[-*+]\s+(.*)$/, NUMBER = /^\s*(\d{1,9})[.)]\s+(.*)$/;
const TABLE_RULE = /^\s*\|?\s*:?-+:?\s*(?:\|\s*:?-+:?\s*)*\|?\s*$/, TASK = /^\[([ xX])\]\s+(.*)$/;
const IMAGE = /^!\[([^\]\n]*)\]\(([^()\s]+)(?:\s+"([^"\n]*)")?\)/, IMAGE_AT = new RegExp(IMAGE.source.slice(1), "y");
const NUMBER_CELL = /^[-+−]?(?:\d{1,3}(?:,\d{3})+|\d+)(?:\.\d+)?\s*(?:%|[A-Za-z]{1,3}|원|건|개|명|시간|분|초|배)?$/;
const WORD = /[\p{L}\p{N}]/u, LINK = /^\[([^\]\n]+)\]\(([^()\s]+(?:\([^()\s]*\)[^()\s]*)*)\)/, LINK_SCHEMES = new Set(["http:", "https:", "mailto:"]);

export function imagesOnly(text: string): DocImage[] | null {
  const images: DocImage[] = [];
  for (let at = 0; ;) {
    while (at < text.length && /\s/.test(text[at])) at += 1;
    if (at === text.length) return images.length ? images : null;
    IMAGE_AT.lastIndex = at;
    const match = IMAGE_AT.exec(text);
    if (!match) return null;
    images.push({ alt: match[1], src: match[2], title: match[3] ?? null });
    at = IMAGE_AT.lastIndex;
  }
}

const isTableStart = (src: readonly string[], at: number) => src[at].includes("|") && src[at + 1] !== undefined && src[at + 1].includes("|") && TABLE_RULE.test(src[at + 1]) && src[at + 1].includes("-");
const startsBlock = (src: readonly string[], at: number) => FENCE.test(src[at]) || HEADING.test(src[at]) || QUOTE.test(src[at]) || RULE.test(src[at]) || BULLET.test(src[at]) || NUMBER.test(src[at]) || isTableStart(src, at);
const breaks = (list: readonly ComponentChildren[]): ComponentChildren[] => list.flatMap((line, i) => (i ? [<br key={`br${i}`} />, line] : [line]));

function blocks(input: readonly string[], doc?: DocRules): VNode[] {
  const src = input.slice(), out: VNode[] = [], inline = (t: string) => inlineOf(t, doc);
  for (let at = 0; at < src.length; ) {
    const line = src[at], key = out.length;
    if (!line.trim()) { at += 1; continue; }
    const fence = FENCE.exec(line);
    if (fence) {
      const mark = fence[1], close = new RegExp(`^ {0,3}${mark[0] === "`" ? "`" : "~"}{${mark.length},}\\s*(.*)$`);
      let end = src.length, after = "";
      for (let i = at + 1; i < src.length; i++) { const m = close.exec(src[i]); if (m) { end = i; after = m[1].trim(); break; } }
      const body = src.slice(at + 1, end);
      // A chat reply draws its code as a code block; a document's rules draw their own or the plain block.
      out.push(doc ? (doc.fence(fence[2].trim(), body, key) ?? <pre key={key} class="md-code"><code>{body.join("\n")}</code></pre>) : <CodeBlock key={key} lang={fence[2].trim().split(/\s/)[0]} lines={body} />);
      if (after) src[end] = after;
      at = after ? end : end + 1; continue;
    }
    const heading = HEADING.exec(line);
    if (heading) {
      if (doc) { const Tag = `h${Math.min(4, (/#+/.exec(line)?.[0].length ?? 1) + 1)}` as "h2" | "h3" | "h4"; out.push(<Tag key={key}>{inline(heading[1])}</Tag>); }
      else out.push(<p key={key} class="md-heading"><strong>{inline(heading[1])}</strong></p>);
      at += 1; continue;
    }
    if (RULE.test(line)) { out.push(<hr key={key} />); at += 1; continue; }
    if (QUOTE.test(line)) {
      const inner: string[] = [];
      for (let m = QUOTE.exec(src[at] ?? ""); m; m = QUOTE.exec(src[at] ?? "")) { inner.push(m[1]); at += 1; }
      out.push(<blockquote key={key}>{blocks(inner, doc)}</blockquote>); continue;
    }
    if (BULLET.test(line) || NUMBER.test(line)) {
      const numbered = NUMBER.exec(line), items: string[][] = [];
      while (at < src.length) {
        const item = numbered ? NUMBER.exec(src[at]) : BULLET.exec(src[at]), nested = BULLET.exec(src[at]) ?? NUMBER.exec(src[at]);
        if (item) items.push([numbered ? item[2] : item[1]]);
        else if (nested && /^\s/.test(src[at])) items.push([nested.at(-1) ?? ""]);
        else if (src[at].trim() && /^\s/.test(src[at]) && items.length) items.at(-1)?.push(src[at].trim());
        else break;
        at += 1;
      }
      const children = items.map((item, i) => {
        const task = TASK.exec(item[0]);
        if (!task) return <li key={i}>{breaks(item.map(inline))}</li>;
        const done = task[1] !== " ";
        return <li key={i} class="md-task"><input type="checkbox" class="md-check" checked={done} disabled aria-label={done ? W.done : W.notDone} />{breaks([task[2], ...item.slice(1)].map(inline))}</li>;
      });
      out.push(numbered ? <ol key={key} start={Number(numbered[1])}>{children}</ol> : <ul key={key}>{children}</ul>); continue;
    }
    if (isTableStart(src, at)) {
      const head = cells(line), align = cells(src[at + 1]).map((c) => (c.endsWith(":") ? (c.startsWith(":") ? "center" : "right") : c.startsWith(":") ? "left" : undefined)), rows: string[][] = [];
      at += 2;
      while (at < src.length && src[at].includes("|") && src[at].trim()) rows.push(cells(src[at++]));
      out.push(<MdTable key={key} report={Boolean(doc)} head={head} rows={rows} align={align} heads={head.map(inline)} cells={rows.map((r) => head.map((_, c) => inline(r[c] ?? "")))} />); continue;
    }
    const paragraph = [line];
    at += 1;
    while (at < src.length && src[at].trim() && !startsBlock(src, at)) paragraph.push(src[at++]);
    const alone = doc ? imagesOnly(paragraph.join(" ")) : null;
    if (doc && alone) { const images = alone.map((img, i) => doc.image(img, i)); out.push(images.length === 1 ? <div key={key} class="report-figure-one">{images[0]}</div> : doc.gallery(images, key)); }
    else out.push(<p key={key}>{breaks(paragraph.map(inline))}</p>);
  }
  return out;
}

export function tableOf(src: readonly string[]): { readonly head: string[]; readonly rows: string[][] } | null {
  const at = src.findIndex((_, i) => isTableStart(src, i));
  if (at < 0) return null;
  const rows: string[][] = [];
  for (let r = at + 2; r < src.length && src[r].includes("|") && src[r].trim(); r += 1) rows.push(cells(src[r]));
  return { head: cells(src[at]), rows };
}

export function cellNumber(cell: string): number | null {
  const text = cell.replace(/[*_`]/g, "").trim();
  return NUMBER_CELL.test(text) ? Number(text.replace(/−/, "-").replace(/,/g, "").replace(/[^\d.+-]+$/u, "").trim()) : null;
}

function MdTable({ report, head, rows, align, heads, cells: body }: { report: boolean; head: readonly string[]; rows: readonly string[][]; align: readonly (string | undefined)[]; heads: readonly ComponentChildren[]; cells: readonly (readonly ComponentChildren[])[] }) {
  // A column whose filled cells are all numbers is set right, in a reply as in a report; a written alignment still wins.
  const numbers = head.map((_, c) => { const filled = rows.map((r) => (r[c] ?? "").trim()).filter(Boolean); return filled.length > 0 && filled.every((cell) => NUMBER_CELL.test(cell.replace(/[*_`]/g, ""))); });
  const style = (c: number) => (align[c] ? { textAlign: align[c] } : undefined);
  return (
    <div class={report ? "md-table report-table" : "md-table"} tabIndex={report ? 0 : undefined}>
      <table>
        <thead><tr>{head.map((_, i) => <th key={i} scope={report ? "col" : undefined} class={numbers[i] ? "is-number" : undefined} style={style(i)}>{heads[i]}</th>)}</tr></thead>
        <tbody>{rows.map((_, i) => <tr key={i}>{head.map((name, c) => <td key={c} class={numbers[c] ? "is-number" : undefined} style={style(c)} data-label={report ? plainLine(name) : undefined}>{report ? <span>{body[i][c]}</span> : body[i][c]}</td>)}</tr>)}</tbody>
      </table>
    </div>
  );
}

function cells(row: string): string[] {
  const out: string[] = [];
  let cell = "", ticks = 0;
  for (let at = 0; at < row.length; at += 1) {
    const ch = row[at];
    if (ch === "\\" && row[at + 1] === "|") { cell += "|"; at += 1; }
    else if (ch === "`") { ticks = ticks ? 0 : 1; cell += ch; }
    else if (ch === "|" && !ticks) { out.push(cell); cell = ""; }
    else cell += ch;
  }
  out.push(cell);
  const trimmed = out.map((each) => each.trim());
  if (/^\s*\|/.test(row)) trimmed.shift();
  if (/\|\s*$/.test(row)) trimmed.pop();
  return trimmed;
}

function safeHref(address: string): string | null { try { return LINK_SCHEMES.has(new URL(address).protocol) ? address : null; } catch { return null; } }

function inlineOf(text: string, doc?: DocRules): ComponentChildren[] {
  const inline = (inner: string) => inlineOf(inner, doc), out: ComponentChildren[] = [];
  let plain = "", at = 0;
  const flush = () => { if (plain) out.push(plain); plain = ""; };
  while (at < text.length) {
    const ch = text[at];
    if (ch === "\\" && at + 1 < text.length && /[\\`*_[\]()#>|~!-]/.test(text[at + 1])) { plain += text[at + 1]; at += 2; continue; }
    if (ch === "`") {
      const run = /^`+/.exec(text.slice(at))?.[0] ?? "`", end = text.indexOf(run, at + run.length);
      if (end > at) { flush(); const code = text.slice(at + run.length, end); out.push(<code key={out.length}>{code.length > 2 && code.startsWith(" ") && code.endsWith(" ") ? code.slice(1, -1) : code}</code>); at = end + run.length; continue; }
      plain += run; at += run.length; continue;
    }
    const docImage = doc && ch === "!" && text[at + 1] === "[" ? IMAGE.exec(text.slice(at)) : null;
    if (doc && docImage) { flush(); out.push(doc.image({ alt: docImage[1], src: docImage[2], title: docImage[3] ?? null }, out.length)); at += docImage[0].length; continue; }
    const image = ch === "!" && text[at + 1] === "[" ? LINK.exec(text.slice(at + 1)) : null;
    if (image) { plain += `!${image[0]}`; at += image[0].length + 1; continue; }
    if (ch === "[") {
      const link = LINK.exec(text.slice(at)), href = link ? safeHref(link[2]) : null;
      if (link && href) { flush(); out.push(<a key={out.length} href={href} target="_blank" rel="noopener noreferrer">{inline(link[1])}</a>); at += link[0].length; continue; }
      if (link) { plain += link[0]; at += link[0].length; continue; }
    }
    if (ch === "*" || ch === "_") {
      const dbl = text[at + 1] === ch, mark = dbl ? ch + ch : ch, end = closing(text, at, mark);
      if (end > 0) { flush(); const inner = inline(text.slice(at + mark.length, end)); out.push(dbl ? <strong key={out.length}>{inner}</strong> : <em key={out.length}>{inner}</em>); at = end + mark.length; continue; }
      plain += mark; at += mark.length; continue;
    }
    plain += ch; at += 1;
  }
  flush();
  return out;
}

function closing(text: string, at: number, mark: string): number {
  const after = text[at + mark.length];
  if (!after || /\s/.test(after) || (mark[0] === "_" && at > 0 && WORD.test(text[at - 1]))) return -1;
  for (let end = text.indexOf(mark, at + mark.length); end > 0; end = text.indexOf(mark, end + 1)) {
    if (end === at + mark.length || /\s/.test(text[end - 1]) || text[end - 1] === "\\") continue;
    if (mark.length === 1 && text[end + 1] === mark) { end += 1; continue; }
    if (mark[0] === "_" && WORD.test(text[end + mark.length] ?? "")) continue;
    return end;
  }
  return -1;
}

export function plainLine(text: string): string {
  const line = text.split("\n").find((e) => e.trim() && !FENCE.test(e) && !RULE.test(e) && !TABLE_RULE.test(e)) ?? "";
  return line
    .replace(/^\s*(?:>\s?)+/, "").replace(/^\s*(?:#{1,6}\s+|(?:[-*+]|\d{1,9}[.)])\s+(?:\[[ xX]\]\s+)?)/, "")
    .replace(/!?\[([^\]\n]+)\]\([^()\s]+(?:\([^()\s]*\)[^()\s]*)*\)/g, "$1").replace(/(`+)(.+?)\1/g, "$2")
    .replace(/(\*\*|__)(?=\S)(.+?)(?<=\S)\1/g, "$2").replace(/\*(?=\S)(.+?)(?<=\S)\*/g, "$1")
    .replace(/(?<![\p{L}\p{N}])_(?=\S)(.+?)(?<=\S)_(?![\p{L}\p{N}])/gu, "$1").replace(/\s*\|\s*/g, " ").trim();
}
