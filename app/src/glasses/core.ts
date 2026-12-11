import { HttpSource } from "../data/http-source";

/** The glasses client's source: the core at `core`, named `glasses` on every request it asks a client name for. */
export const coreSource = (core: string, send: typeof fetch = fetch): HttpSource =>
  new HttpSource("glasses", { fetch: (input, init) => send(new URL(String(input), core), init), location: { href: core } });
