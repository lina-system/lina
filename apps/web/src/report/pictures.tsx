import type { ComponentChildren } from "preact";
import { useLayoutEffect, useRef } from "preact/hooks";
import { REPORT_WORD } from "../../../client/src/words";
import { BackIcon, ChevronIcon } from "../ui/icons";

export interface StripPicture { readonly name: string; readonly thumb: ComponentChildren }
/** The control a step came from: a viewer that draws each picture in a new screen gives it the focus back. */
export type StepControl = "prev" | "next" | "thumb";
type Move = (at: number, control: StepControl) => void;

const SWIPE_PX = 48;

/** The arrow keys step between the pictures and Escape closes, before any frame under the viewer reads the key. */
export function usePictureKeys(keys: { at: number; count: number; onMove: Move; onClose?: () => void; skip?: (event: KeyboardEvent) => boolean }): void {
  const latest = useRef(keys);
  latest.current = keys;
  useLayoutEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      const { at, count, onMove, onClose, skip } = latest.current;
      if (event.isComposing || event.altKey || event.ctrlKey || event.metaKey || skip?.(event)) return;
      if (event.key === "Escape" && onClose) onClose();
      else if (event.key === "ArrowLeft" && at > 0) onMove(at - 1, "prev");
      else if (event.key === "ArrowRight" && at < count - 1) onMove(at + 1, "next");
      else return;
      event.preventDefault();
      event.stopPropagation();
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, []);
}

/** A picture on the dark stage: which one it is, the steps beside it and a thumbnail of each. A sideways swipe steps too. */
export function PictureStage({ pictures, at, onMove, name, caption, close, countId, children }: {
  pictures: readonly StripPicture[]; at: number; onMove: Move; name?: string; caption?: ComponentChildren; close?: ComponentChildren; countId?: string; children: ComponentChildren;
}) {
  const from = useRef<Touch | null>(null), strip = useRef<HTMLDivElement>(null), many = pictures.length > 1;
  useLayoutEffect(() => {
    const box = strip.current, shown = box?.children[at] as HTMLElement | undefined;
    if (box && shown) box.scrollLeft = shown.offsetLeft - (box.clientWidth - shown.offsetWidth) / 2;
  }, [at, pictures.length]);
  const step = (to: number, control: "prev" | "next", label: string) => (
    <button type="button" class="picture-step" data-step={control} aria-label={label} title={label} disabled={!pictures[to]} onClick={() => onMove(to, control)}>
      {control === "prev" ? <BackIcon /> : <ChevronIcon />}
    </button>
  );
  return (
    <div class="picture-stage" onTouchStart={(e) => { from.current = e.touches.length === 1 && !strip.current?.contains(e.target as Node) ? e.touches[0] : null; }}
      onTouchEnd={(e) => {
        const start = from.current;
        from.current = null;
        if (!start) return;
        const end = e.changedTouches[0], dx = end.clientX - start.clientX;
        if (Math.abs(dx) <= SWIPE_PX || Math.abs(dx) <= Math.abs(end.clientY - start.clientY)) return;
        const to = at + (dx < 0 ? 1 : -1);
        if (pictures[to]) onMove(to, dx < 0 ? "next" : "prev");
      }}>
      {many || close ? <div class="picture-bar">
        <span class="picture-count" data-testid={countId}>{REPORT_WORD.imageCount(at + 1, pictures.length)}</span>
        <span class="picture-name one-line">{name}</span>{close}
      </div> : null}
      <div class={many ? "picture-view" : "picture-view is-alone"}>
        {many && step(at - 1, "prev", REPORT_WORD.imagePrev)}
        <div class="picture-paper">{children}</div>
        {many && step(at + 1, "next", REPORT_WORD.imageNext)}
      </div>
      {caption}
      {many && <div class="picture-strip" ref={strip} role="group" aria-label={REPORT_WORD.image}>
        {pictures.map((picture, i) => <button key={i} type="button" class="picture-pick" data-step={i === at ? "thumb" : undefined} aria-current={i === at ? "true" : undefined} aria-label={picture.name} title={picture.name} onClick={() => i !== at && onMove(i, "thumb")}>{picture.thumb}</button>)}
      </div>}
    </div>
  );
}
