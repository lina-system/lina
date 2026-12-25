import type { AgentTalkHistory } from "../api/client";
import { WORK_ONLY } from "../../../web/src/mode";
import { APP_BUILD } from "../../../web/src/version";
import { HttpSource } from "./http-source";
import type { Source } from "./source";
import { readStorage, writeStorage } from "./storage";
import { SIGN_IN_KEY } from "./token";

export interface StoredRoute { readonly data: unknown; readonly receivedAt?: number; }
export interface StoredSnapshot { readonly cursor: string; readonly owner: string | null; readonly routes: Readonly<Record<string, StoredRoute>>; }
/** A conversation's address on this device: an agent's chat or a goal's thread. */
export type TalkAddress = `agent:${string}` | `goal:${string}`;
/** The newest messages of a conversation as the core last gave them; `skipped` counts the older ones left out. */
export interface StoredTalk { readonly at: number; readonly skipped: number; readonly history: AgentTalkHistory; }
export type StoredTalks = Readonly<Partial<Record<TalkAddress, StoredTalk>>>;
export interface StoredCopy {
  load(): StoredSnapshot | null; save(snapshot: StoredSnapshot): void;
  loadTalks(): StoredTalks; saveTalks(talks: StoredTalks): void;
  /** Drops the lists and the conversations, and changes the mark. It spares the copy of a sign-in that took this one's place, unless `whoever` is true. */
  clear(whoever?: boolean): void;
  /** Shared by the tabs of this browser: an answer asked for under another mark is not kept. */
  mark(): string | null;
}
export const STORED_FORMAT = 1;
export const STORED_MAX_CHARS = 2_000_000, STORED_TALKS_MAX_CHARS = 1_000_000, STORED_TALK_MESSAGES = 200;
export type StoredMode = "work" | "full";
interface Kept extends StoredSnapshot { readonly format: number; readonly app: string; readonly mode?: StoredMode; readonly signIn?: string | null; }
interface KeptTalks { readonly format: number; readonly app: string; readonly signIn: string | null; readonly talks: StoredTalks; }
export const storedMode = (workOnly: boolean = WORK_ONLY): StoredMode => (workOnly ? "work" : "full");
export const storedKey = (origin: string, workOnly: boolean = WORK_ONLY) => `lina-app:stored:${origin}${workOnly ? ":work" : ""}`;
export const storedTalksKey = (origin: string, workOnly: boolean = WORK_ONLY) => `${storedKey(origin, workOnly)}:talks`;

export function storedTalk(history: AgentTalkHistory, at: number): StoredTalk {
  const messages = history.messages.slice(-STORED_TALK_MESSAGES);
  // A reply under way belongs to the moment it was read, so it is not kept.
  return { at, skipped: history.messages.length - messages.length, history: { agent: history.agent, session_id: history.session_id, messages: messages.map(({ state, ...message }) => (state === "interrupted" ? { ...message, state } : message)) } };
}

export interface StoredOptions { readonly storage?: () => Pick<Storage, "getItem" | "setItem" | "removeItem">; readonly origin?: string; readonly app?: string; readonly workOnly?: boolean; }

export function storedCopy(source: Source, options: StoredOptions = {}): StoredCopy | null {
  if (!(source instanceof HttpSource)) return null;
  const store = () => { try { return (options.storage ?? (() => window.localStorage))(); } catch { return null; } };
  const workOnly = options.workOnly ?? WORK_ONLY, mode = storedMode(workOnly);
  const key = storedKey(options.origin ?? window.location.origin, workOnly), app = options.app ?? APP_BUILD;
  const talksKey = storedTalksKey(options.origin ?? window.location.origin, workOnly);
  const clearTalks = () => { writeStorage(talksKey, null, store()); };
  const markKey = `${key}:mark`;
  const clear = (whoever = false) => { if (source.replaced && !whoever) return; writeStorage(key, null, store()); clearTalks(); writeStorage(markKey, `${Date.now()}:${Math.random()}`, store()); };
  // The copy belongs to the sign-in it was read under; nobody else is shown it (lina#2459).
  const signIn = () => readStorage(SIGN_IN_KEY, store());
  return {
    load() {
      let kept: Partial<Kept> | null;
      try { const text = readStorage(key, store()); kept = text === null ? null : (JSON.parse(text) as Partial<Kept>); } catch { clear(); return null; }
      if (kept === null) return null;
      if (!source.current || (kept.signIn ?? null) !== signIn()) { clear(); return null; }
      const keptMode: StoredMode = kept.mode === "work" ? "work" : "full";
      if (kept.format !== STORED_FORMAT || kept.app !== app || keptMode !== mode || typeof kept.cursor !== "string" || typeof kept.routes !== "object" || kept.routes === null) { clear(); return null; }
      return { cursor: kept.cursor, owner: typeof kept.owner === "string" ? kept.owner : null, routes: kept.routes };
    },
    save(snapshot) {
      // An answer to the former sign-in can still come after another one was stored (lina#1202).
      if (!source.current) return;
      const text = JSON.stringify({ format: STORED_FORMAT, app, mode, signIn: signIn(), ...snapshot } satisfies Kept);
      if (text.length <= STORED_MAX_CHARS) {
        if (writeStorage(key, text, store())) return;
        // The lists come before the conversations when the browser has no room for both.
        clearTalks();
        if (writeStorage(key, text, store())) return;
      }
      clear();
    },
    loadTalks() {
      if (!source.current) return {};
      try {
        const text = readStorage(talksKey, store()), kept = text === null ? null : (JSON.parse(text) as Partial<KeptTalks>);
        if (kept?.format === STORED_FORMAT && kept.app === app && (kept.signIn ?? null) === signIn() && typeof kept.talks === "object" && kept.talks !== null) return kept.talks;
        if (kept === null) return {};
      } catch { /* Unreadable text is dropped below. */ }
      clearTalks();
      return {};
    },
    saveTalks(talks) {
      if (!source.current) return;
      const fits: [string, StoredTalk][] = [];
      let room = STORED_TALKS_MAX_CHARS;
      for (const [address, talk] of Object.entries(talks).sort((a, b) => b[1]!.at - a[1]!.at)) {
        const size = JSON.stringify(talk).length;
        if (size > room) continue;
        room -= size; fits.push([address, talk!]);
      }
      if (!fits.length || !writeStorage(talksKey, JSON.stringify({ format: STORED_FORMAT, app, signIn: signIn(), talks: Object.fromEntries(fits) } satisfies KeptTalks), store())) clearTalks();
    },
    clear,
    mark: () => readStorage(markKey, store()),
  };
}
