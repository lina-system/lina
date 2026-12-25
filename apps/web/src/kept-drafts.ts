import { newMessageId } from "../../client/src/api/client";
import { HttpSource } from "../../client/src/data/http-source";
import type { Source } from "../../client/src/data/source";
import type { Store } from "../../client/src/data/store";
import { readStorage, storageOf, writeStorage } from "../../client/src/data/storage";
import { readToken } from "../../client/src/data/token";
import { hasUnsavedEdit } from "./screens/desk-versions";
import { goalDraftsBusy, keptGoalDrafts, restoreGoalDrafts, type KeptGoalDraft } from "./screens/goal-thread";
import { chatsBusy, keptChats, restoreChats, type KeptChat } from "./screens/talk";
import type { SettingsEdits } from "./ui/settings-edits";
import { viewTextUnsaved } from "./views/view";

// One build writes what the next one reads: a change to what a kept draft holds takes a new format.
const FORMAT = 1;
export interface KeptDrafts { readonly format: number; readonly account: string; readonly chats: readonly KeptChat[]; readonly goals: readonly KeptGoalDraft[]; }
export type ReloadHeld = "busy" | "unsaved" | "setting" | "failed" | "stopped";

// A random name for the stored sign-in, so that kept drafts name their account without a copy of its token.
const ACCOUNT_KEY = "lina-app:drafts-account";

/** Whose drafts a page holds; `null` while nobody is signed in. The synthetic scene has one person and no sign-in. */
function accountOf(source: Source): string | null {
  if (!(source instanceof HttpSource)) return "synthetic";
  if (readToken() === null) return null;
  if (readStorage(ACCOUNT_KEY) === null) writeStorage(ACCOUNT_KEY, newMessageId());
  return readStorage(ACCOUNT_KEY);
}

// IndexedDB, since attached pictures outgrow session storage. The key in session storage keeps each tab's drafts its own.
// A key starts with the time it was made, so what a closed tab left behind can be told by its age.
const DATABASE = "lina-app", DRAFTS = "drafts", TAB_KEY = "lina-app:kept-drafts", LEFT_BEHIND_MS = 7 * 24 * 60 * 60 * 1000;
const NEW_PAGE_MS = 15_000;
// The time of a clearing that has not finished. It stays until one does, so that a page that starts later goes on with it.
const CLEARING_KEY = "lina-app:drafts-clearing", CLEARING_MS = 3_000;

async function inDrafts<T>(run: (drafts: IDBObjectStore) => IDBRequest<T>): Promise<T> {
  const opening = indexedDB.open(DATABASE, 1);
  opening.onupgradeneeded = () => opening.result.createObjectStore(DRAFTS);
  const database = await new Promise<IDBDatabase>((resolve, reject) => {
    opening.onsuccess = () => resolve(opening.result);
    opening.onerror = () => reject(opening.error);
  });
  try {
    const change = database.transaction(DRAFTS, "readwrite"), request = run(change.objectStore(DRAFTS));
    await new Promise<void>((resolve, reject) => {
      change.oncomplete = () => resolve();
      change.onabort = () => reject(change.error);
    });
    return request.result;
  } finally { database.close(); }
}

// Text outside the conversations is not kept over a reload. A field that opens with a saved value names that value in `data-saved`,
// and what waits for a save without a field of its own, such as a chosen file, stands in an element with `data-unsaved`.
const TEXT_FIELDS = "textarea, input:not([type=search], [type=checkbox], [type=radio], [type=color], [type=range])";
const unsaved = () => viewTextUnsaved() || document.querySelector("[data-unsaved]") !== null || [...document.querySelectorAll<HTMLInputElement | HTMLTextAreaElement>(TEXT_FIELDS)]
  .some((field) => field.value !== (field.dataset.saved ?? "") && !field.closest(".talk-form, [data-search]"));

// A setting waits its turn between two writes, and one that lost to another window's save is offered again: neither is kept.
function heldBy(store: Store, edits: SettingsEdits): ReloadHeld | null {
  if (store.writing > 0 || edits.busy || edits.hidden || chatsBusy(store) || goalDraftsBusy(store)) return "busy";
  if (unsaved() || hasUnsavedEdit(store.source)) return "unsaved";
  return edits.held ? "setting" : null;
}

/** Reloads the page with every unsent draft kept for the next start of the sign-in this page has. It returns only when the page stays, with the reason. */
export async function reloadKeepingDrafts(store: Store, token: string | null, edits: SettingsEdits): Promise<ReloadHeld> {
  // Named only now: windows that start together may each name the same sign-in, and the last name stays. The drafts here
  // are not those of a sign-in another window stored since, so they have no account and are not kept.
  const key = `${Date.now()}:${newMessageId()}`, account = readToken() === token ? accountOf(store.source) : "";
  // Asked inside the change itself: one that begins before the name is cleared is followed by the clearing of all drafts.
  const stands = () => account === "synthetic" || (readStorage(ACCOUNT_KEY) === account && readToken() === token);
  let kept: string | null = null, held = heldBy(store, edits);
  try {
    if (account === null) throw new Error("local storage refused the account's name");
    // The page stays in use while a save runs, so the drafts are saved again until a save holds them as they are.
    while (held === null) {
      const drafts = JSON.stringify({ format: FORMAT, account, chats: keptChats(store), goals: keptGoalDrafts(store) } satisfies KeptDrafts);
      if (drafts !== kept) {
        await inDrafts((all): IDBRequest => (stands() ? all.put(drafts, key) : all.delete(key)));
        kept = drafts;
      } else if (!document.body.inert) {
        // The next page may take seconds to come, and no save follows this one. Leaving the field ends an open Hangul
        // composition, whose syllable reaches the draft only then.
        document.body.inert = true;
        if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
        await new Promise((resolve) => setTimeout(resolve));
      } else {
        if (!writeStorage(TAB_KEY, key, storageOf("session"))) throw new Error("session storage refused the drafts' key");
        window.location.reload();
        await new Promise((resolve) => setTimeout(resolve, NEW_PAGE_MS));
        // This page is still here. A new one that came now would lose what is typed from here on.
        window.stop();
        writeStorage(TAB_KEY, null, storageOf("session"));
        held = "stopped";
        break;
      }
      held = heldBy(store, edits);
    }
  } catch (error) {
    console.error("the drafts were not kept, so the page was not reloaded", error);
    held = "failed";
  }
  document.body.inert = false;
  if (kept !== null) await inDrafts((all) => all.delete(key)).catch((error) => console.error("the unused drafts were not removed", error));
  return held;
}

export async function readKeptDrafts(): Promise<KeptDrafts | null> {
  const key = readStorage(TAB_KEY, storageOf("session"));
  if (key === null) return null;
  const found = await inDrafts<string | undefined>((all) => all.get(key));
  const drafts: KeptDrafts | null = found === undefined ? null : JSON.parse(found);
  return drafts?.format === FORMAT ? drafts : null;
}

/** Another account may have signed in since the drafts were kept, in this window or in another. */
export function restoreDrafts(store: Store, drafts: KeptDrafts): void {
  if (drafts.account !== accountOf(store.source)) return;
  restoreChats(store, drafts.chats);
  restoreGoalDrafts(store, drafts.goals);
}

/** Once the first draw stands: removes the drafts it restored or refused, and any that a closed tab or a failed start left behind. */
export async function dropRestoredDrafts(restored: boolean): Promise<void> {
  const key = restored ? readStorage(TAB_KEY, storageOf("session")) : null;
  if (restored) writeStorage(TAB_KEY, null, storageOf("session"));
  const due = readStorage(CLEARING_KEY);
  if (due !== null) await clearUntil(due);
  await inDrafts((all) => {
    if (key !== null) all.delete(key);
    return all.delete(IDBKeyRange.upperBound(String(Date.now() - LEFT_BEHIND_MS)));
  });
}

/** Leaves what was kept after `due`: a late clearing must not take the drafts of whoever signed in since. */
async function clearUntil(due: string): Promise<void> {
  await inDrafts((all) => all.delete(IDBKeyRange.upperBound(`${due};`)));
  if (readStorage(CLEARING_KEY) === due) writeStorage(CLEARING_KEY, null);
}

/**
 * For a device that is forgotten or gets another token: no tab's kept drafts stay on it, and a save still under way is nobody's.
 * It rejects when the database fails or does not answer in time. Nobody is given the drafts then either, since their account
 * has lost its name, and every start of the app tries again to remove them.
 */
export async function clearKeptDrafts(): Promise<void> {
  const due = String(Date.now());
  writeStorage(CLEARING_KEY, due);
  writeStorage(ACCOUNT_KEY, null);
  writeStorage(TAB_KEY, null, storageOf("session"));
  let timer: ReturnType<typeof setTimeout> | undefined;
  const late = new Promise<never>((_, reject) => { timer = setTimeout(() => reject(new Error("the drafts' database did not answer in time")), CLEARING_MS); });
  try { await Promise.race([clearUntil(due), late]); } finally { clearTimeout(timer); }
}
