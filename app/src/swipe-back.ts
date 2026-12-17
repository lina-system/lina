import { captureScroll, edgeSwipe, phoneRegions, restoreScroll } from "./ui/canon/phone-stack";
import { REDUCED_MOTION } from "./stack-motion";

export type SwipeContext = {
  standalone: () => boolean;
  atRoot: () => boolean;
  busy: () => boolean;
  onBack: () => void;
};

type Point = Pick<Touch, "clientX" | "clientY"> & { timeStamp: number };

export function swipeBack(context: SwipeContext) {
  let drag: ReturnType<typeof edgeSwipe>;
  return {
    start(point: Point, width: number) {
      drag = context.standalone() && !context.atRoot() && !context.busy() ? edgeSwipe(point, width) : undefined;
    },
    move(point: Point) { return drag?.move(point); },
    end(point: Point) {
      const active = drag;
      drag = undefined;
      if (!active || context.atRoot() || context.busy()) return false;
      if (!active.finish(point.timeStamp)) return false;
      context.onBack();
      return true;
    },
    cancel() { drag = undefined; },
  };
}

export function stackBusy(doc: Document = document): boolean {
  return doc.documentElement.dataset.nav !== undefined || doc.querySelector(".menu-sheet, .settings-sheet") !== null;
}

export function isStandalone(host: { matchMedia?: (query: string) => { matches: boolean }; navigator: { standalone?: boolean } } = window as never): boolean {
  return host.matchMedia?.("(display-mode: standalone)").matches === true || host.navigator.standalone === true;
}

export function bindSwipeBack(context: SwipeContext, screen: HTMLElement) {
  const target = screen.ownerDocument;
  let previous: { screen: HTMLElement; scroll: Record<string, number> } | undefined;
  const clear = () => {
    previous?.screen.remove();
    screen.style.removeProperty("translate");
    previous?.screen.style.removeProperty("translate");
  };
  const capture = () => {
    if (!context.standalone() || window.matchMedia?.(REDUCED_MOTION).matches) return;
    const copy = screen.cloneNode(true);
    if (!(copy instanceof HTMLElement)) return;
    copy.setAttribute("inert", "");
    copy.setAttribute("aria-hidden", "true");
    copy.classList.add("swipe-preview");
    for (const el of copy.querySelectorAll("[id]")) el.removeAttribute("id");
    previous = { screen: copy, scroll: captureScroll(phoneRegions(screen.querySelector<HTMLElement>(".phone-main")!)) };
  };
  const swipe = swipeBack(context);
  const at = (event: TouchEvent): Point | null => {
    const touch = event.changedTouches[0];
    return touch ? { clientX: touch.clientX, clientY: touch.clientY, timeStamp: event.timeStamp } : null;
  };
  const onStart = (event: TouchEvent) => {
    const point = at(event);
    if (point && event.touches.length === 1) swipe.start(point, window.innerWidth);
    else onCancel();
  };
  const onMove = (event: TouchEvent) => {
    const point = at(event);
    const progress = point && swipe.move(point);
    if (!progress || !previous || screen.querySelector(".detail-sheet, .side-sheet")) return;
    if (event.cancelable) event.preventDefault();
    if (!previous.screen.isConnected) {
      screen.before(previous.screen);
      restoreScroll(phoneRegions(previous.screen.querySelector<HTMLElement>(".phone-main")!), previous.scroll);
    }
    previous.screen.style.translate = progress.previousPercent + "%";
    screen.style.translate = progress.currentPercent + "%";
  };
  const onEnd = (event: TouchEvent) => {
    const point = at(event);
    if (!point || !swipe.end(point)) onCancel();
  };
  const onCancel = () => { swipe.cancel(); clear(); };
  target.addEventListener("touchstart", onStart, { passive: true });
  target.addEventListener("touchmove", onMove, { passive: false });
  target.addEventListener("touchend", onEnd, { passive: true });
  target.addEventListener("touchcancel", onCancel, { passive: true });
  const unbind = () => {
    onCancel();
    target.documentElement.style.removeProperty("--pop-from");
    target.documentElement.style.removeProperty("--pop-under");
    target.removeEventListener("touchstart", onStart);
    target.removeEventListener("touchmove", onMove);
    target.removeEventListener("touchend", onEnd);
    target.removeEventListener("touchcancel", onCancel);
  };
  return {
    capture,
    unbind,
    reset() {
      const style = target.documentElement.style;
      style.setProperty("--pop-from", screen.style.translate);
      style.setProperty("--pop-under", previous?.screen.style.translate ?? "");
      onCancel();
      previous = undefined;
    },
  };
}
