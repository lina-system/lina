import { useEffect, useState } from "preact/hooks";
import type { Store } from "../../../../client/src/data/store";
import { parse, type Route } from "../../router";

// What was searched, and the row to give the focus back to, outlive the menu: a phone mounts it anew on each return.
// Two results can share an address, so the opened one is known by its row as well.
interface Find { query: string; opened: string | null; row: string | null; focus: boolean; }
const finds = new WeakMap<Store, Find>();
export const inSettings = (route: Route) => route.name === "settings" || route.name === "nodes" || (route.name === "setting" && route.page !== "me");

export function useFind(store: Store) {
  const [, redraw] = useState(0);
  let held = finds.get(store);
  if (!held) finds.set(store, held = { query: "", opened: null, row: null, focus: false });
  const find = held;
  useEffect(() => () => {
    // A found schedule or scenario opens outside settings; Back from it returns to the same results.
    if (!inSettings(parse(window.location.hash)) && window.location.hash !== find.opened) finds.delete(store);
  }, [store]);
  return { find, search: (query: string) => { find.query = query; redraw((n) => n + 1); } };
}
