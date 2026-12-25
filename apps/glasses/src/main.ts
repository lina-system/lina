import { waitForEvenAppBridge } from "@evenrealities/even_hub_sdk";
import { HttpSource } from "../../client/src/data/http-source";
import { chooseSource } from "../../web/src/data/select";
import { readToken, writeToken } from "../../client/src/data/token";
import { LANGUAGE } from "../../client/src/language";
import { W } from "../../client/src/words";
import { coreSource } from "./core";
import { Lens } from "./lens";

declare const __LINA_GLASSES_CORE__: string;
declare const __LINA_GLASSES_INPUT_CHECK__: boolean;

function tokenForm(root: HTMLElement): void {
  const form = document.createElement("form");
  const input = Object.assign(document.createElement("input"), { type: "password", placeholder: W.appToken, autocomplete: "off" });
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

document.documentElement.lang = LANGUAGE;
const root = document.getElementById("app");
if (!root) throw new Error("missing #app");
const bridge = await waitForEvenAppBridge();
if (__LINA_GLASSES_INPUT_CHECK__ && new URLSearchParams(location.search).has("input")) {
  const { InputCheck } = await import("./input");
  new InputCheck(bridge, root).start();
} else {
  const picked = chooseSource();
  const live = picked instanceof HttpSource;
  const lens = new Lens(bridge, live ? coreSource(__LINA_GLASSES_CORE__) : picked);
  if (live) tokenForm(root);
  if (live && !readToken()) lens.block(W.lensNoToken);
  else lens.start();
}
