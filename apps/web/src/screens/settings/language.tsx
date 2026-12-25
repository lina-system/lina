import { useState } from "preact/hooks";
import { chooseLanguage, chosenLanguage, LANGUAGE, LANGUAGES, type Language } from "../../../../client/src/language";
import { W } from "../../../../client/src/words";
import { useApp } from "../../ui/parts";
import { ChoiceRow, Group } from "../settings-parts";

export const languageName = LANGUAGES.find(({ code }) => code === LANGUAGE)?.name;

export function LanguagePage() {
  const { reload } = useApp(), [error, setError] = useState<string>(), [changing, setChanging] = useState(false);
  const choose = async (language: Language) => {
    const before = chosenLanguage();
    if (!chooseLanguage(language)) return setError(W.languageUnkept);
    setError(undefined);
    setChanging(true);
    const held = await reload();
    chooseLanguage(before);
    setChanging(false);
    setError({ busy: W.updateBusy, unsaved: W.updateUnsaved, setting: W.updateSetting, failed: W.updateFailed, stopped: W.languageStopped }[held]);
  };
  return (
    <Group title={W.language} cards error={error} testid="settings-language">
      {LANGUAGES.map(({ code, name }) => <ChoiceRow key={code} mark="radio" title={name} chosen={code === LANGUAGE} disabled={changing} onChoose={() => void choose(code)} />)}
    </Group>
  );
}
