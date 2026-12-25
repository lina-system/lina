import { render } from "preact";
import { Boot } from "./boot";
import { bootstrapLabel } from "../../client/src/data/http-source";
import { LANGUAGE } from "../../client/src/language";
import { chooseSource } from "./data/select";
import { readKeptDrafts } from "./kept-drafts";
import { bindKeyboardInset } from "./keyboard-inset";
import { bindPairLink } from "./pair-link";
import { nameApp, registerServiceWorker } from "./pwa";
import { bindTheme } from "./theme";
import "./design/tokens.css";
import "./app.css";
import "./chat.css";
import "./ui/canon/canon.css";
import "./views/view.css";

bindPairLink();
document.documentElement.lang = LANGUAGE;
nameApp();
bindTheme();
bindKeyboardInset();
registerServiceWorker();

const root = document.getElementById("app");
if (!root) throw new Error("missing #app");
void readKeptDrafts()
  .catch((error) => { console.error("the kept drafts could not be read", error); return null; })
  .then((drafts) => render(<Boot source={chooseSource} label={bootstrapLabel()} drafts={drafts} />, root));
