import { HttpSource } from "../../client/src/data/http-source";

export const coreSource = (core: string, send: typeof fetch = fetch): HttpSource =>
  new HttpSource("glasses", { fetch: (input, init) => send(new URL(String(input), core), init), location: { href: core } });
