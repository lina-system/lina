import { createContext, type ComponentChildren } from "preact";
import { createPortal } from "preact/compat";
import { useContext } from "preact/hooks";
import { W } from "../../../../client/src/words";
import { navigate, type Route } from "../../router";
import { BackIcon } from "../../ui/icons";
import { PageHeader } from "../../ui/page-header";
import { useApp } from "../../ui/parts";
import { SettingsMenu } from "./menu";
import "./settings.css";

/** The end of a wide window's page header, which a settings page fills with its own action or state. */
export const HeaderSlot = createContext<HTMLElement | null>(null);
export function HeaderEnd({ children }: { children: ComponentChildren }) {
  const slot = useContext(HeaderSlot);
  return slot ? createPortal(<>{children}</>, slot) : null;
}

/** A wide window's settings menu: a column of its own, which stays while the page beside it changes. */
export function SettingsColumn({ route }: { route: Route }) {
  const { page: layer } = useApp(), page = route.name === "nodes" || (route.name === "setting" && route.page === "device") ? "nodes" : route.name === "setting" ? route.page : "";
  return (
    <div class="settings-side" inert={layer === "search"}>
      <PageHeader kind="goals-head" tools={<button type="button" class="tool" aria-label={W.me} title={W.me} onClick={() => navigate({ name: "setting", page: "me" }, { replace: true, direction: "pop" })} data-testid="settings-back"><BackIcon /></button>}><h2>{W.settings}</h2></PageHeader>
      <SettingsMenu page={page} device={page.startsWith("device/") ? page.slice("device/".length) : null} />
    </div>
  );
}

/** A phone has the search on its index and shows every other page alone. */
export function SettingsShell({ page, children }: { page: string; children: ComponentChildren }) {
  const { wide } = useApp();
  if (wide) return <div class="settings-body">{children}</div>;
  return page ? <>{children}</> : <SettingsMenu page="">{children}</SettingsMenu>;
}
