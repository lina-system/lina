import { Component, render } from "preact";
import { useState } from "preact/hooks";
import { App } from "./app";
import { bootstrapLabel } from "./data/http-source";
import { choosePushHost, chooseSource } from "./data/select";
import { nextPaint, Store } from "./data/store";
import { storedCopy } from "./data/stored";
import { bindKeyboardInset } from "./keyboard-inset";
import { registerServiceWorker } from "./pwa";
import "./design/tokens.css";
import "./app.css";

bindKeyboardInset();
registerServiceWorker();

const root = document.getElementById("app");
if (!root) throw new Error("missing #app");
const source = chooseSource();
const stored = storedCopy(source);
const pushHost = choosePushHost(source);
const label = bootstrapLabel();

/** One start of the app: its store opens from the kept copy, which can throw as it builds the first screen's model. */
function Started() {
  const [store] = useState(() => new Store(source, { afterPaint: nextPaint, stored }));
  return <App store={store} pushHost={pushHost} label={label} />;
}

/**
 * An error while the app draws (lina-app#420): the kept copy goes and the app starts once more from the core; a second
 * error shows its one line in the sign-in frame. The token and the device's settings stay.
 */
class Boot extends Component<object, { starts: number; failed: string | null }> {
  state = { starts: 1, failed: null };

  componentDidCatch(error: unknown) {
    console.error(error);
    if (this.state.starts > 1) {
      this.setState({ failed: String(error instanceof Error ? error.message : error).split("\n")[0] });
      return;
    }
    stored?.clear();
    this.setState({ starts: 2 });
  }

  render() {
    if (this.state.failed !== null) {
      return (
        <div class="token-entry" data-testid="draw-failed">
          <p class="write-error" role="alert">
            {this.state.failed}
          </p>
        </div>
      );
    }
    return <Started key={this.state.starts} />;
  }
}

render(<Boot />, root);
