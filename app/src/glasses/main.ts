import { waitForEvenAppBridge } from "@evenrealities/even_hub_sdk";
import { HttpSource } from "../data/http-source";
import { chooseSource } from "../data/select";
import { readToken, writeToken } from "../data/token";
import { W } from "../words";
import { Lens } from "./lens";

declare const __LINA_GLASSES_CORE__: string;

/**
 * The glasses client is served by the maker's phone app, not by the core: the core's origin is fixed at build time
 * (its manifest names the same one), and every read goes there with the app token kept in this web view.
 */
function coreSource(): HttpSource {
  const core = __LINA_GLASSES_CORE__;
  return new HttpSource({ fetch: (input, init) => fetch(new URL(String(input), core), init), location: { href: core } });
}

/** The phone's own screen: the app token, asked while none is kept or the core refused the one kept. */
function tokenForm(root: HTMLElement): void {
  const form = document.createElement("form");
  const input = Object.assign(document.createElement("input"), { type: "password", placeholder: W.appTokenAsk, autocomplete: "off" });
  input.setAttribute("aria-label", W.appToken);
  const button = Object.assign(document.createElement("button"), { type: "submit", textContent: W.enter });
  const error = Object.assign(document.createElement("p"), { role: "alert" });
  form.append(input, button, error);
  form.addEventListener("submit", (event) => {
    event.preventDefault();
    const token = input.value.trim();
    if (!token) return;
    if (!writeToken(token)) {
      error.textContent = W.appTokenUnkept;
      return;
    }
    location.reload();
  });
  root.replaceChildren(form);
}

const root = document.getElementById("app");
if (!root) throw new Error("missing #app");
const picked = chooseSource();
const live = picked instanceof HttpSource;
const lens = new Lens(await waitForEvenAppBridge(), live ? coreSource() : picked);
if (live) tokenForm(root);
if (live && !readToken()) lens.block(W.lensNoToken);
else lens.start();
