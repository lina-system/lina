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
