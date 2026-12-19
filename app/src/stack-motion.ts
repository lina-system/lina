import type { Direction, Motion } from "./router";

type Transition = { finished: Promise<unknown> };
export type MotionHost = {
  document: {
    documentElement: { dataset: Record<string, string | undefined> };
    startViewTransition?: (update: () => Promise<void>) => Transition;
  };
  matchMedia?: (query: string) => { matches: boolean };
};

export const REDUCED_MOTION = "(prefers-reduced-motion: reduce)";

export function slideMotion(host: MotionHost = window as unknown as MotionHost): Motion {
  return (direction: Direction, apply) => {
    const doc = host.document;
    const reduced = host.matchMedia?.(REDUCED_MOTION).matches ?? false;
    if (direction === "none" || (reduced && direction !== "tab") || typeof doc.startViewTransition !== "function") {
      void apply();
      return;
    }
    const root = doc.documentElement;
    root.dataset.nav = direction;
    const transition = doc.startViewTransition(apply);
    void transition.finished.finally(() => {
      if (root.dataset.nav === direction) delete root.dataset.nav;
    });
  };
}
