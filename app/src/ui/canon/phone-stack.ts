type Regions = Readonly<Record<string, HTMLElement>>;
type Visit<Route> = { route: Route; scroll: Map<string, [number, number]> };

export function createPhoneStack<Route>(initial: Route) {
  const history: Visit<Route>[] = [];
  let current: Visit<Route> = { route: initial, scroll: new Map() };
  return {
    get route() { return current.route; },
    get previous() { return history.at(-1)?.route; },
    push(route: Route, regions: Regions) {
      if (route === current.route) return;
      for (const [name, el] of Object.entries(regions)) current.scroll.set(name, [el.scrollLeft, el.scrollTop]);
      history.push(current);
      current = { route, scroll: new Map() };
    },
    back() {
      const previous = history.pop();
      if (!previous) return;
      current = previous;
      return current.route;
    },
    restore(regions: Regions) {
      for (const [name, el] of Object.entries(regions)) {
        [el.scrollLeft, el.scrollTop] = current.scroll.get(name) ?? [0, 0];
      }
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
