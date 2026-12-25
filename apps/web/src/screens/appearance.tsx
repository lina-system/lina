import { chooseScheme, useScheme, type Theme } from "../theme";
import { DeviceKindIcon, EyeIcon, MoonIcon, SunIcon } from "../ui/icons";
import { W } from "../../../client/src/words";
import "./appearance.css";

const SCHEMES = [
  { scheme: "light", label: W.themeLight, Glyph: SunIcon, shows: ["light"] },
  { scheme: "dark", label: W.themeDark, Glyph: MoonIcon, shows: ["dark"] },
  { scheme: "system", label: W.themeSystem, Glyph: DeviceKindIcon, shows: ["light", "dark"] },
] as const;

const Mini = ({ theme }: { theme: Theme }) => (
  <span class="scheme-mini" data-scheme={theme}><span class="mini-rail"><i /><i /><i /></span><span class="mini-page"><i /><span class="mini-card"><i /><i /><b /></span></span></span>
);

export function Appearance() {
  const chosen = useScheme();
  return (
    <section class="group-card appearance">
      <h2>{W.theme}</h2>
      <div class="scheme-options" role="group" aria-label={W.theme}>
        {SCHEMES.map(({ scheme, label, Glyph, shows }) => (
          <button key={scheme} type="button" aria-pressed={chosen === scheme} onClick={() => chooseScheme(scheme)} data-testid={`me-theme-${scheme}`}>
            <span class="scheme-view" aria-hidden="true">{shows.map((theme) => <Mini key={theme} theme={theme} />)}</span>
            <span class="scheme-name"><Glyph />{label}</span>
          </button>
        ))}
      </div>
    </section>
  );
}

export function SchemeRow() {
  const chosen = useScheme();
  return (
    <div class="profile-row profile-mode"><EyeIcon /><span>{W.theme}</span>
      <div class="scheme-segments" role="group" aria-label={W.theme}>{SCHEMES.map(({ scheme, label }) => <button key={scheme} type="button" aria-pressed={chosen === scheme} onClick={() => chooseScheme(scheme)} data-testid={`theme-${scheme}`}>{label}</button>)}</div>
    </div>
  );
}
