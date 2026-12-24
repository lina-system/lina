import { useEffect, useLayoutEffect, useRef } from "preact/hooks";
import type { RouteName } from "../../../../client/src/api/client";
import { connectionWord, devicesOf } from "../../../../client/src/model/settings";
import { findPlaces, settingPlaces, type SettingPlace } from "../../../../client/src/model/settings-places";
import { SETTINGS_WORD as S } from "../../../../client/src/settings-words";
import { usageWords as U } from "../../../../client/src/usage-words";
import { SEP, W } from "../../../../client/src/words";
import { useService } from "../../data/use-service";
import { href } from "../../router";
import { DriveIcon, LaptopIcon, NodeIcon, SearchIcon } from "../../ui/icons";
import { Link } from "../../ui/parts";
import { pageHref } from "../settings-parts";
import { useFind } from "./find";
import { INDEX, PAGE_ICON, PAGES, settingAncestors, type MenuPage } from "./pages";
import { useSettings } from "./state";

const READS: readonly (readonly [RouteName, string])[] = [["agents", W.agents], ["connections", U.connections], ["devices", W.machine]];
const MENU: readonly { title: string; pages: readonly MenuPage[] }[] = INDEX.map(({ title, pages }) => ({ title, pages: pages.flatMap((page): MenuPage[] => (page === "devices" ? [page, "nodes"] : [page])) }));
const ROLE_ICON = { work: LaptopIcon, files: DriveIcon, person: NodeIcon } as const;

const rowOf = (place: SettingPlace) => [...place.path, place.title].join("/");
const rowAt = (link: Element) => link.closest<HTMLElement>("li")?.dataset.row ?? null;

function Results({ query, opened }: { query: string; opened: string | null }) {
  const { settings, store } = useSettings(), scenarios = useService(store.source.readScenarios);
  useEffect(() => { store.ensure([["connections"], ["devices"]]); }, [store]);
  if (store.denied) return <p class="settings-none" role="alert" data-testid="settings-denied">{W.agentDenied}</p>;
  const found = findPlaces(settingPlaces({
    settings, agents: store.get("agents")?.agents ?? [], devices: store.get("devices"),
    connections: store.status("connections") === "ok" ? store.get("connections")?.connections ?? [] : [],
    scenarios: scenarios?.kind === "data" ? scenarios.data : [],
  }), query);
  const unread = READS.map(([name, word]) => ({ name, word, status: store.status(name) })).filter(({ status }) => status !== "ok");
  const failed = unread.filter(({ status }) => status !== "pending"), here = window.location.hash;
  const open = found.filter((place) => href(place.to) === here), current = open.find((place) => rowOf(place) === opened) ?? open[0];
  return (
    <div data-testid="settings-results">
      {found.length > 0 && <ul class="settings-found" aria-label={S.results}>
        {found.map((place) => {
          const to = href(place.to), where = [place.path.join(S.pathMark), place.scope].filter(Boolean).join(SEP);
          return <li key={rowOf(place)} data-row={rowOf(place)} data-testid="settings-result"><Link href={to} class="settings-item" current={place === current} label={[place.title, where].join(SEP)}>
            <span class="lines"><span class="title wrap-line">{place.title}</span><span class="sub wrap-line">{where}</span></span>
          </Link></li>;
        })}
      </ul>}
      {!found.length && !unread.length && <p class="settings-none" role="status" data-testid="settings-none">{W.searchNone}</p>}
      {unread.map(({ name, word, status }) => <p key={name} class="settings-none" role={status === "pending" ? "status" : "alert"} data-testid="settings-unread">{status === "pending" ? S.reading(word) : S.unread(word)}</p>)}
      {failed.length > 0 && <button type="button" class="text-button" onClick={() => void store.invalidate(failed.map(({ name }) => [name] as const))}>{W.retry}</button>}
    </div>
  );
}

function DeviceList({ device }: { device: string | null }) {
  const { settings, store } = useSettings(), rows = devicesOf(settings, store.get("devices"));
  return (
    <ul class="settings-devices" aria-label={S.deviceList}>
      {rows.map((row) => {
        const Icon = ROLE_ICON[row.role], failing = row.tools.filter((tool) => tool.state === "failing").map((tool) => tool.name).join(", ");
        const state = row.role === "person" ? W.statusOnly : [connectionWord(row), failing && W.toolFailing(failing)].filter(Boolean).join(SEP);
        const dot = row.role === "person" || row.connected === null ? "is-unknown" : row.connected === false ? "is-offline" : failing ? "is-failing" : "is-online";
        return <li key={row.name} title={state || undefined}><Link href={pageHref(`device/${row.name}`)} class="settings-item" current={row.name === device} label={[row.name, state].filter(Boolean).join(SEP)}>
          <Icon /><span class="one-line">{row.name}</span><span class={`settings-dot ${dot}`} aria-hidden="true" />
        </Link></li>;
      })}
    </ul>
  );
}

function Categories({ page, device }: { page: string; device: string | null }) {
  const { settings, store } = useSettings();
  // A device's own row takes the mark; one that is not in the list leaves it on the list.
  const listed = devicesOf(settings, store.get("devices")).some((row) => row.name === device);
  const open = device === null ? [page, ...settingAncestors(page)] : listed ? [] : ["devices"];
  return <>{MENU.map(({ title, pages }) => (
    <section key={title} aria-label={title}>
      <h2 class="settings-menu-head">{title}</h2>
      <ul>{pages.map((each) => {
        const Icon = PAGE_ICON[each];
        return <li key={each} data-testid={`menu-${each}`}>
          <Link href={each === "nodes" ? href({ name: "nodes" }) : pageHref(each)} class="settings-item" current={open.includes(each)}><Icon /><span class="one-line">{each === "nodes" ? W.nodes : PAGES[each]}</span></Link>
          {each === "devices" && device !== null && <DeviceList device={device} />}
        </li>;
      })}</ul>
    </section>
  ))}</>;
}

/** Search over the categories. `children` stands where the results would, while nothing is searched. */
export function SettingsMenu({ page, device = null, children }: { page: string; device?: string | null; children?: preact.ComponentChildren }) {
  const { store, wide } = useSettings(), { find, search } = useFind(store), menu = useRef<HTMLElement>(null), field = useRef<HTMLInputElement>(null);
  const asked = find.query.trim() !== "";
  useLayoutEffect(() => {
    const own = menu.current;
    const links = [...(own?.querySelectorAll<HTMLAnchorElement>("a.settings-item") ?? [])];
    if (find.focus) links.find((link) => link.getAttribute("href") === find.opened && rowAt(link) === find.row)?.focus({ preventScroll: true });
    find.focus = false;
  }, []);
  useLayoutEffect(() => { menu.current?.querySelector("[aria-current=page]")?.scrollIntoView?.({ block: "nearest" }); }, [page, device]);
  const clear = () => { search(""); field.current?.focus(); };
  const onKeyDown = (event: KeyboardEvent) => {
    if (event.isComposing || !asked) return;
    const links = [...(menu.current?.querySelectorAll<HTMLAnchorElement>("[data-testid=settings-result] a") ?? [])], at = links.indexOf(document.activeElement as HTMLAnchorElement);
    if (event.key === "Escape") clear();
    else if (event.key === "ArrowDown" && links.length) links[Math.min(at + 1, links.length - 1)].focus();
    else if (event.key === "ArrowUp" && at >= 0) (at ? links[at - 1] : field.current)?.focus();
    else if (event.key === "Enter" && event.target === field.current) links[0]?.click();
    else return;
    // The searched list is the top layer: what lies under it, such as an open device page, keeps its place.
    event.preventDefault();
  };
  const onClickCapture = (event: MouseEvent) => {
    const link = (event.target as Element).closest("a.settings-item");
    if (link) Object.assign(find, { opened: link.getAttribute("href"), row: rowAt(link), focus: true });
  };
  return (
    <nav ref={menu} class={wide ? "settings-menu" : "settings-menu is-phone settings"} aria-label={S.menu} data-testid="settings-menu" onKeyDown={onKeyDown} onClickCapture={onClickCapture}>
      <div class="settings-search">
        <SearchIcon />
        <input ref={field} type="search" value={find.query} placeholder={S.search} aria-label={S.search} autoComplete="off" spellcheck={false} onInput={(event) => search(event.currentTarget.value)} data-testid="settings-search" />
        {asked && <button type="button" class="text-button" aria-label={W.searchClear} onClick={clear} data-testid="settings-search-clear">{W.delete}</button>}
      </div>
      {asked ? <Results query={find.query} opened={find.row} /> : children ?? <Categories page={page} device={device} />}
    </nav>
  );
}
