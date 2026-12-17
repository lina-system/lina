type Regions = Readonly<Record<string, HTMLElement>>;
type Visit<Route> = { route: Route; scroll: Record<string, number> };

export function phoneRegions(screen: HTMLElement) {
  const regions: Record<string, HTMLElement> = { main: screen };
  for (const selector of [".sidebar-scroll", ".talk-attached"]) {
    const el = screen.querySelector<HTMLElement>(selector);
    if (el) regions[selector] = el;
  }
  return regions;
}

export function captureScroll(regions: Regions) {
  const scroll: Record<string, number> = {};
  for (const [name, el] of Object.entries(regions)) {
    scroll[name] = el.scrollTop;
    scroll[name + ":left"] = el.scrollLeft;
  }
  return scroll;
}

export function restoreScroll(regions: Regions, scroll: Readonly<Record<string, number>>) {
  for (const [name, el] of Object.entries(regions)) {
    el.scrollLeft = scroll[name + ":left"] ?? 0;
    el.scrollTop = scroll[name] ?? 0;
  }
}

export function createPhoneStack<Route>(initial: Route) {
  const history: Visit<Route>[] = [];
  let current: Visit<Route> = { route: initial, scroll: {} };
  return {
    get route() { return current.route; },
    get previous() { return history.at(-1)?.route; },
    push(route: Route, regions: Regions) {
      if (route === current.route) return;
      current.scroll = captureScroll(regions);
      history.push(current);
      current = { route, scroll: {} };
    },
    back() {
      const previous = history.pop();
      if (!previous) return;
      current = previous;
      return current.route;
    },
    restore(regions: Regions) {
      restoreScroll(regions, current.scroll);
    },
  };
}

type Sample = Pick<PointerEvent, "clientX" | "clientY" | "timeStamp">;

// Start on primary pointer down. Discard the gesture on pointer cancel.
export function edgeSwipe(start: Sample, width: number) {
  if (start.clientX < 0 || start.clientX > 32 || width <= 0) return;
  let last = start;
  let velocity = 0;
  let distance = 0;
  let vertical = false;
  return {
    move(point: Sample) {
      const dx = Math.max(0, point.clientX - start.clientX);
      if (!distance && Math.abs(point.clientY - start.clientY) > Math.max(dx, 7)) vertical = true;
      if (vertical || (!distance && dx < 5)) return;
      const elapsed = point.timeStamp - last.timeStamp;
      if (elapsed >= 8 || (!distance && elapsed > 0)) {
        velocity = (point.clientX - last.clientX) / elapsed;
        last = point;
      }
      distance = dx;
      const progress = Math.min(dx / width, 1);
      return { currentPercent: 100 * progress, previousPercent: -30 * (1 - progress) };
    },
    finish(timeStamp: number) {
      return distance >= width * 0.4 || (distance > 0 && timeStamp - last.timeStamp < 100 && velocity > 0.45);
    },
  };
}
