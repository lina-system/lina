import type { VNode } from "preact";
import { createPortal } from "preact/compat";
import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import type { ReportImage } from "../../../client/src/data/source";
import { docBlocks, type DocImage, type DocRules } from "../markdown";
import { REPORT_WORD } from "../../../client/src/words";
import { CodeBlock } from "../kit/code-block";
import { CloseIcon } from "../ui/icons";
import { blockFence } from "./blocks";
import { PictureStage, usePictureKeys } from "./pictures";

export function ownImage(reportId: string, src: string): number | null {
  const own = /^(?:\.\/)?images\/(\d{1,4})$/.exec(src) ?? new RegExp(`^/reports/${reportId}/images/(\\d{1,4})$`).exec(src);
  return own ? Number(own[1]) : null;
}

interface Shown { readonly key: string; readonly url: string; readonly caption: string; }
type Loaded = string | "failed";

function useImages(reportId: string, revision: string, positions: readonly number[], load: (position: number, signal: AbortSignal) => Promise<ReportImage>): ReadonlyMap<number, Loaded> {
  const [loaded, setLoaded] = useState<ReadonlyMap<number, Loaded>>(new Map());
  const drawn = useRef(new Map<number, () => void>());
  useEffect(() => {
    const abort = new AbortController();
    for (const [pos, release] of drawn.current) if (!positions.includes(pos)) { release(); drawn.current.delete(pos); }
    setLoaded((before) => new Map([...before].filter(([pos]) => positions.includes(pos))));
    for (const pos of positions) {
      void load(pos, abort.signal).then((image) => {
        if (abort.signal.aborted) { if (image.ok) image.release(); return; }
        drawn.current.get(pos)?.();
        if (image.ok) drawn.current.set(pos, () => image.release());
        else drawn.current.delete(pos);
        setLoaded((before) => new Map(before).set(pos, image.ok ? image.url : "failed"));
      });
    }
    return () => abort.abort();
  }, [`${reportId}:${revision}:${positions.join(",")}`]);
  useEffect(() => () => { for (const r of drawn.current.values()) r(); drawn.current.clear(); }, []);
  return loaded;
}

export function ReportBody({ reportId, body, revision = "", loadImage }: { reportId: string; body: string; revision?: string; loadImage: (position: number, signal: AbortSignal) => Promise<ReportImage> }) {
  const [open, setOpen] = useState<string | null>(null);
  const shown: Shown[] = [], positions: number[] = [];
  const collect: DocRules = {
    fence: blockFence((lines) => docBlocks(lines, collect)),
    image: (image, key) => { const p = ownImage(reportId, image.src); if (p !== null && !positions.includes(p)) positions.push(p); return <span key={key} />; },
    gallery: (images, key) => <span key={key}>{images}</span>,
  };
  docBlocks(body, collect);
  const images = useImages(reportId, revision, positions, loadImage), occurrences = new Map<number, number>();
  const imageNode = (image: DocImage, key: number): VNode => {
    const caption = image.title ?? image.alt, position = ownImage(reportId, image.src);
    const occurrence = position === null ? 0 : (occurrences.get(position) ?? 0) + 1;
    if (position !== null) occurrences.set(position, occurrence);
    const label = caption ? `[${REPORT_WORD.image}: ${caption}] ` : "";
    if (position === null) return <span key={key} class="report-image-outside" data-testid="report-image-outside">{label}{REPORT_WORD.imageOutside}</span>;
    const url = images.get(position);
    if (url === "failed") return <span key={key} class="report-image-outside" data-testid="report-image-failed">{label}{REPORT_WORD.imageFailed}</span>;
    if (url === undefined) return <span key={key} class="report-figure"><span class="report-image is-loading" role="img" aria-label={caption || REPORT_WORD.image} aria-busy="true" data-testid="report-image-loading" />{caption ? <span class="report-caption">{caption}</span> : null}</span>;
    const place = `${position}#${occurrence}`;
    shown.push({ key: place, url, caption });
    return <span key={key} class="report-figure"><button type="button" class="report-image" onClick={() => setOpen(place)} aria-label={REPORT_WORD.imageOpen(caption || REPORT_WORD.image)}><img src={url} alt={image.alt} decoding="async" /></button>{caption ? <span class="report-caption">{caption}</span> : null}</span>;
  };
  const block = blockFence((lines) => docBlocks(lines, rules));
  const rules: DocRules = { fence: (info, lines, key) => block(info, lines, key) ?? <CodeBlock key={key} lang={info.split(/\s/)[0]} lines={lines} />, image: imageNode, gallery: (imgs, key) => <div key={key} class="report-gallery" data-count={imgs.length}>{imgs}</div> };
  const blocks = docBlocks(body, rules), at = open === null ? -1 : shown.findIndex((e) => e.key === open);
  useEffect(() => { if (open !== null && at < 0) setOpen(null); }, [open, at]);
  return <><div class="md report-body">{blocks}</div>{at >= 0 ? <Lightbox images={shown} at={at} onMove={(i) => setOpen(shown[i].key)} onClose={() => setOpen(null)} /> : null}</>;
}

function Lightbox({ images, at, onMove, onClose }: { images: readonly Shown[]; at: number; onMove: (index: number) => void; onClose: () => void }) {
  const layer = useRef<HTMLDivElement>(null), close = useRef<HTMLButtonElement>(null), image = images[at];
  useLayoutEffect(() => { const opener = document.activeElement as HTMLElement | null; close.current?.focus(); return () => opener?.focus?.(); }, []);
  // A step that reaches an end disables the control it came from, which would leave the keyboard with nothing in the layer.
  useLayoutEffect(() => { const active = document.activeElement; if (active === document.body || active?.matches(":disabled")) close.current?.focus(); }, [at]);
  usePictureKeys({ at, count: images.length, onMove, onClose });
  const keepFocus = (e: KeyboardEvent) => {
    if (e.key !== "Tab") return;
    const controls = [...layer.current!.querySelectorAll<HTMLElement>("button:not(:disabled)")], [first, last] = [controls[0], controls[controls.length - 1]];
    if (document.activeElement !== (e.shiftKey ? first : last)) return;
    e.preventDefault();
    (e.shiftKey ? last : first).focus();
  };
  return createPortal(
    <div class="report-lightbox" role="dialog" aria-modal="true" aria-label={image.caption || REPORT_WORD.image} data-testid="report-lightbox" ref={layer} onKeyDown={keepFocus} onClick={(e) => e.target === e.currentTarget && onClose()}>
      <PictureStage at={at} onMove={onMove} countId="report-lightbox-count" pictures={images.map((each) => ({ name: each.caption || REPORT_WORD.image, thumb: <img class="result-thumb" src={each.url} alt="" /> }))}
        caption={image.caption ? <p class="report-lightbox-caption">{image.caption}</p> : null}
        close={<button type="button" class="picture-close" aria-label={REPORT_WORD.close} title={REPORT_WORD.close} ref={close} onClick={onClose}><CloseIcon /></button>}>
        <img src={image.url} alt={image.caption} />
      </PictureStage>
    </div>,
    document.body,
  );
}
