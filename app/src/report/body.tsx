import type { VNode } from "preact";
import { createPortal } from "preact/compat";
import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import type { ReportImage } from "../data/source";
import { docBlocks, type DocImage, type DocRules } from "../markdown";
import { REPORT_WORD } from "../words";
import { blockFence } from "./blocks";

export function ownImage(reportId: string, src: string): number | null {
  const own = /^(?:\.\/)?images\/(\d{1,4})$/.exec(src) ?? new RegExp(`^/reports/${reportId}/images/(\\d{1,4})$`).exec(src);
  return own ? Number(own[1]) : null;
}

interface Shown {

  readonly key: string;
  readonly url: string;
  readonly caption: string;
}

type Loaded = string | "failed";

function useImages(reportId: string, revision: string, positions: readonly number[], load: (position: number, signal: AbortSignal) => Promise<ReportImage>): ReadonlyMap<number, Loaded> {
  const [loaded, setLoaded] = useState<ReadonlyMap<number, Loaded>>(new Map());
  const drawn = useRef(new Map<number, () => void>());
  const key = `${reportId}:${revision}:${positions.join(",")}`;
  useEffect(() => {
    const abort = new AbortController();
    for (const [position, release] of drawn.current)
      if (!positions.includes(position)) {
        release();
        drawn.current.delete(position);
      }
    setLoaded((before) => new Map([...before].filter(([position]) => positions.includes(position))));
    for (const position of positions)
      void load(position, abort.signal).then((image) => {
        if (abort.signal.aborted) {
          if (image.ok) image.release();
          return;
        }
        drawn.current.get(position)?.();
        if (image.ok) drawn.current.set(position, () => image.release());
        else drawn.current.delete(position);
        setLoaded((before) => new Map(before).set(position, image.ok ? image.url : "failed"));
      });
    return () => abort.abort();
  }, [key]);
  useEffect(
    () => () => {
      for (const release of drawn.current.values()) release();
      drawn.current.clear();
    },
    [],
  );
  return loaded;
}

export function ReportBody({ reportId, body, revision = "", loadImage }: { reportId: string; body: string; revision?: string; loadImage: (position: number, signal: AbortSignal) => Promise<ReportImage> }) {

  const [open, setOpen] = useState<string | null>(null);
  const shown: Shown[] = [];

  const positions: number[] = [];
  const collect: DocRules = {
    fence: blockFence((lines) => docBlocks(lines, collect)),
    image: (image, key) => {
      const position = ownImage(reportId, image.src);
      if (position !== null && !positions.includes(position)) positions.push(position);
      return <span key={key} />;
    },
    gallery: (images, key) => <span key={key}>{images}</span>,
  };
  docBlocks(body, collect);
  const images = useImages(reportId, revision, positions, loadImage);
  const rules: DocRules = {
    fence: blockFence((lines) => docBlocks(lines, rules)),
    image: (image, key) => imageNode(image, key),
    gallery: (images, key) => (
      <div key={key} class="report-gallery" data-count={images.length}>
        {images}
      </div>
    ),
  };
  const occurrences = new Map<number, number>();
  function imageNode(image: DocImage, key: number): VNode {
    const caption = image.title ?? image.alt;
    const position = ownImage(reportId, image.src);
    const occurrence = position === null ? 0 : (occurrences.get(position) ?? 0) + 1;
    if (position !== null) occurrences.set(position, occurrence);
    if (position === null) return <span key={key} class="report-image-outside" data-testid="report-image-outside">{caption ? `[${REPORT_WORD.image}: ${caption}] ` : ""}{REPORT_WORD.imageOutside}</span>;
    const url = images.get(position);
    if (url === "failed") return <span key={key} class="report-image-outside" data-testid="report-image-failed">{caption ? `[${REPORT_WORD.image}: ${caption}] ` : ""}{REPORT_WORD.imageFailed}</span>;
    if (url === undefined) {
      return (
        <span key={key} class="report-figure">
          <span class="report-image is-loading" role="img" aria-label={caption || REPORT_WORD.image} aria-busy="true" data-testid="report-image-loading" />
          {caption ? <span class="report-caption">{caption}</span> : null}
        </span>
      );
    }
    const place = `${position}#${occurrence}`;
    shown.push({ key: place, url, caption });
    return (
      <span key={key} class="report-figure">
        <button type="button" class="report-image" onClick={() => setOpen(place)} aria-label={REPORT_WORD.imageOpen(caption || REPORT_WORD.image)}><img src={url} alt={image.alt} decoding="async" /></button>
        {caption ? <span class="report-caption">{caption}</span> : null}
      </span>
    );
  }
  const blocks = docBlocks(body, rules);
  const at = open === null ? -1 : shown.findIndex((each) => each.key === open);
  useEffect(() => {
    if (open !== null && at < 0) setOpen(null);
  }, [open, at]);
  return (
    <>
      <div class="md report-body">{blocks}</div>
      {at >= 0 ? <Lightbox images={shown} at={at} onMove={(index) => setOpen(shown[index].key)} onClose={() => setOpen(null)} /> : null}
    </>
  );
}

function Lightbox({ images, at, onMove, onClose }: { images: readonly Shown[]; at: number; onMove: (index: number) => void; onClose: () => void }) {
  const close = useRef<HTMLButtonElement>(null);
  const image = images[at];
  const prev = at > 0 ? at - 1 : null;
  const next = at < images.length - 1 ? at + 1 : null;
  useLayoutEffect(() => {
    const opener = document.activeElement as HTMLElement | null;
    close.current?.focus();
    return () => opener?.focus?.();
  }, []);
  const current = useRef({ prev, next, onMove, onClose });
  current.current = { prev, next, onMove, onClose };
  useLayoutEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      const now = current.current;
      if (event.key === "Escape") now.onClose();
      else if (event.key === "ArrowLeft" && now.prev !== null) now.onMove(now.prev);
      else if (event.key === "ArrowRight" && now.next !== null) now.onMove(now.next);
      else return;
      event.preventDefault();
      event.stopPropagation();
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, []);
  return createPortal(
    <div class="report-lightbox" role="dialog" aria-modal="true" aria-label={image.caption || REPORT_WORD.image} data-testid="report-lightbox" onClick={(event) => event.target === event.currentTarget && onClose()}>
      <div class="report-lightbox-bar">
        <span class="report-lightbox-count" data-testid="report-lightbox-count">{REPORT_WORD.imageCount(at + 1, images.length)}</span>
        <button type="button" class="text-button" ref={close} onClick={onClose}>{REPORT_WORD.close}</button>
      </div>
      <img class="report-lightbox-image" src={image.url} alt={image.caption} />
      {image.caption ? <p class="report-lightbox-caption">{image.caption}</p> : null}
      <div class="report-lightbox-steps">
        <button type="button" class="text-button" disabled={prev === null} onClick={() => prev !== null && onMove(prev)}>{REPORT_WORD.imagePrev}</button>
        <button type="button" class="text-button" disabled={next === null} onClick={() => next !== null && onMove(next)}>{REPORT_WORD.imageNext}</button>
      </div>
    </div>,
    document.body,
  );
}
