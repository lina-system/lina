import { changedValues } from "../../../../client/src/model/settings";
import { SETTINGS_WORD as S } from "../../../../client/src/settings-words";
import { ValueChanges } from "./history";
import { useSettings } from "./state";

/** The change this window could not save, beside what the other window saved. Nothing of it applies until it is saved again. */
export function SettingsConflict() {
  const { edits, settings, models, locked } = useSettings(), held = edits.held;
  if (!held) return null;
  const elsewhere = changedValues(held.elsewhere, settings, models);
  return (
    <section class="settings-notice is-warning settings-conflict" role="alert" aria-label={S.conflict} data-testid="settings-conflict">
      <strong class="title">{S.conflict}</strong>
      {elsewhere.length > 0 && <><span class="sub">{S.elsewhere}</span><ValueChanges values={elsewhere} /></>}
      <span class="sub">{`${S.savedValue} → ${S.myValue}`}</span>
      <ValueChanges values={changedValues(held.mine, settings, models)} names={[S.savedValue, S.myValue]} />
      <span class="settings-ask-actions">
        <button type="button" class="settings-save" disabled={locked} onClick={() => edits.saveHeld()} data-testid="conflict-save">{S.keepMine}</button>
        <button type="button" class="text-button" onClick={() => edits.dropHeld()} data-testid="conflict-drop">{S.useSaved}</button>
      </span>
    </section>
  );
}
