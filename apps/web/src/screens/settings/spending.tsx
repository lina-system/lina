import { useLayoutEffect, useState } from "preact/hooks";
import { parseSpending, SPENDING, SPENDING_FIELDS, spendingText, type SpendingField, type SpendingLimits } from "../../../../client/src/model/spending";
import { SETTINGS_WORD as S } from "../../../../client/src/settings-words";
import { W } from "../../../../client/src/words";
import { ErrorLine } from "../../ui/parts";
import { Group, SettingRow } from "../settings-parts";
import { useSettings } from "./state";

const EDIT = "spending";

export function SpendingGroup() {
  const { edits, locked } = useSettings(), limits = edits.view?.spending;
  // Kept here and not in the form, which goes away while the core does not know this device.
  const [draft, setDraft] = useState<Partial<Record<SpendingField, string>>>({}), [checked, setChecked] = useState(false);
  // Text that came into force is no longer a draft, so its field follows the next change from elsewhere.
  useLayoutEffect(() => setDraft((kept) => Object.fromEntries(SPENDING_FIELDS.flatMap((field) => (kept[field] === undefined || parseSpending(field, kept[field]) === limits?.[field] ? [] : [[field, kept[field]]])))), [limits?.day, limits?.month, limits?.margin_percent]);
  if (!limits || locked) return (
    <Group title={S.spending.title} error={edits.error(EDIT)} testid="settings-spending">
      {SPENDING_FIELDS.map((field) => <SettingRow key={field} title={S.spending[field]} value={limits ? S.spending.value(field, spendingText(field, limits[field])) : W.quotaUnknown} />)}
    </Group>
  );
  const typed = (field: SpendingField) => { const text = draft[field]; return text === undefined ? limits[field] : parseSpending(field, text); };
  const changed = SPENDING_FIELDS.some((field) => typed(field) !== limits[field]);
  const save = (event: SubmitEvent & { currentTarget: HTMLFormElement }) => {
    event.preventDefault();
    if (!changed || edits.writing) return;
    const next = { day: typed("day"), month: typed("month"), margin_percent: typed("margin_percent") }, wrong = SPENDING_FIELDS.find((field) => next[field] === null);
    setChecked(wrong !== undefined);
    if (wrong === undefined) return edits.change(EDIT, { spending: next as SpendingLimits }, { form: true });
    edits.dismiss(EDIT);
    event.currentTarget.querySelector<HTMLInputElement>(`[name=${wrong}]`)?.focus();
  };
  return (
    <section class="settings-group" data-testid="settings-spending"><h2 class="settings-head"><span>{S.spending.title}</span></h2>
    <form class="settings-form settings-spending-form" aria-label={S.spending.title} onSubmit={save}>
      {SPENDING_FIELDS.map((field) => {
        const inForce = spendingText(field, limits[field]), value = typed(field), wrong = checked && value === null, notes = `spending-${field}`;
        const onInput = (text: string) => setDraft(({ [field]: _, ...others }) => (text === inForce && !edits.writing ? others : { ...others, [field]: text }));
        return (
          <div key={field}>
            <label>{field === "margin_percent" ? `${S.spending[field]} (%)` : S.spending[field]}
              <input type="text" inputMode={SPENDING[field].decimals ? "decimal" : "numeric"} name={field} autoComplete="off" value={draft[field] ?? inForce} data-saved={inForce} aria-invalid={wrong} aria-describedby={notes} onInput={(event) => onInput(event.currentTarget.value)} />
            </label>
            <div id={notes}>
              {value !== limits[field] ? <p class="sub">{S.spending.inForce(S.spending.value(field, inForce))}</p> : null}
              <ErrorLine line={wrong ? S.spending.range(spendingText(field, SPENDING[field].most), SPENDING[field].decimals) : undefined} />
            </div>
          </div>
        );
      })}
      <button type="submit" class="settings-save" disabled={!changed || edits.writing} data-testid="spending-save">{W.save}</button>
      <ErrorLine line={edits.error(EDIT)} />
    </form></section>
  );
}
