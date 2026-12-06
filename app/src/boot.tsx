import { Component } from "preact";
import { useState } from "preact/hooks";
import { App } from "./app";
import type { AppLabel } from "./data/http-source";
import { choosePushHost } from "./data/select";
import type { Source } from "./data/source";
import { nextPaint, Store } from "./data/store";
import { storedCopy, type StoredCopy } from "./data/stored";

interface BootProps {
  /** A new source for each start: an HTTP source's ETags belong to the store that read with it. */
  readonly source: () => Source;
  readonly label: AppLabel | null;
}

/** One start of the app: its own source, and its store opened from the kept copy, which can throw as it builds the first screen's model. */
function Started({ source, label, keep }: BootProps & { keep: (stored: StoredCopy | null) => void }) {
  const [opened] = useState(() => {
    const started = source();
    const stored = storedCopy(started);
    keep(stored);
    return { store: new Store(started, { afterPaint: nextPaint, stored }), pushHost: choosePushHost(started) };
  });
  return <App store={opened.store} pushHost={opened.pushHost} label={label} />;
}

/**
 * An error while the app draws (lina-app#420): the kept copy goes and the app starts once more from the core, with a new
 * source that holds no ETags; a second error shows its one line in the sign-in frame. The token and the device's
 * settings stay.
 */
export class Boot extends Component<BootProps, { starts: number; failed: string | null }> {
  state = { starts: 1, failed: null };
  private stored: StoredCopy | null = null;

  componentDidCatch(error: unknown) {
    console.error(error);
    if (this.state.starts > 1) {
      this.setState({ failed: String(error instanceof Error ? error.message : error).split("\n")[0] });
      return;
    }
    this.stored?.clear();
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
    return <Started key={this.state.starts} source={this.props.source} label={this.props.label} keep={(stored) => (this.stored = stored)} />;
  }
}
