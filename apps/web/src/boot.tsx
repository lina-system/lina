import { Component } from "preact";
import { useState } from "preact/hooks";
import { App } from "./app";
import type { AppLabel } from "../../client/src/data/http-source";
import { choosePushHost } from "./data/select";
import type { Source } from "../../client/src/data/source";
import { nextPaint, Store } from "../../client/src/data/store";
import { storedCopy, type StoredCopy } from "../../client/src/data/stored";

interface BootProps { readonly source: () => Source; readonly label: AppLabel | null }

function Started({ source, label, keep }: BootProps & { keep: (stored: StoredCopy | null) => void }) {
  const [opened] = useState(() => {
    const started = source(), stored = storedCopy(started);
    keep(stored);
    return { store: new Store(started, { afterPaint: nextPaint, stored }), pushHost: choosePushHost(started) };
  });
  return <App store={opened.store} pushHost={opened.pushHost} label={label} />;
}

export class Boot extends Component<BootProps, { starts: number; failed: string | null }> {
  state = { starts: 1, failed: null };
  private stored: StoredCopy | null = null;
  componentDidCatch(error: unknown) {
    console.error(error);
    if (this.state.starts > 1) return this.setState({ failed: String(error instanceof Error ? error.message : error).split("\n")[0] });
    this.stored?.clear();
    this.setState({ starts: 2 });
  }
  render() {
    if (this.state.failed !== null) return <div class="token-entry" data-testid="draw-failed"><p class="write-error" role="alert">{this.state.failed}</p></div>;
    return <Started key={this.state.starts} source={this.props.source} label={this.props.label} keep={(stored) => (this.stored = stored)} />;
  }
}
