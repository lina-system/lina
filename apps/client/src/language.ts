import { readStorage, writeStorage } from "./data/storage";
import { en } from "./words-en";

// The Korean tables stand where screens import them, and each passes through `say`. Another language is one file that
// holds every table by the same name, listed here; a missing table or key fails the types and words-en.test.ts.
const FILES = { en };
const KEY = "lina-app:language";

/** Exports of words.ts that read the same in every language, or only join words of the tables. */
type Unworded = "SEP" | "CRUMB" | "BANNED_WORDS" | "SERVICE_NAME" | "serviceName" | "reasonWord" | "todoWord" | "stateLabel" | "runWord";
export type WordTables = Omit<typeof import("./words"), Unworded> & typeof import("./usage-words") & typeof import("./settings-words")
  & Pick<typeof import("./activity/words"), "A"> & Pick<typeof import("./model/desk"), "DESK_WORD"> & typeof import("./views/view-words") & Pick<typeof import("./model/run-line"), "RUN_LINES">;
export type WordFile = WordTables & { readonly LANGUAGE_NAME: string };

export type Language = "ko" | keyof typeof FILES;
export const LANGUAGES: readonly { readonly code: Language; readonly name: string }[] = [
  { code: "ko", name: "한국어" }, { code: "en", name: en.LANGUAGE_NAME },
];

const known = (code: string | null | undefined): Language | null => LANGUAGES.find((each) => each.code === code)?.code ?? null;

/** What was chosen on this device, or null while the browser's language decides. */
export const chosenLanguage = (): Language | null => known(readStorage(KEY));

/** Fixed for the life of the page: tables are read at import, so a new choice shows after a reload. Without a page
 *  there is no person to ask, and `navigator` names the machine's language, so scripts read Korean. */
export const LANGUAGE: Language = typeof document === "undefined" ? "ko"
  : chosenLanguage() ?? known(navigator.language.split("-")[0].toLowerCase()) ?? "ko";

/** False when this browser cannot keep the choice. */
export const chooseLanguage = (language: Language | null): boolean => writeStorage(KEY, language);

/** A table's shape with any words in it. */
type Worded<T> = T extends string ? string : T extends (...args: infer Args) => string ? (...args: Args) => string : { readonly [Key in keyof T]: Worded<T[Key]> };

export function say<const T>(table: keyof WordTables, korean: T): Worded<T> {
  return (LANGUAGE === "ko" ? korean : FILES[LANGUAGE][table]) as Worded<T>;
}
