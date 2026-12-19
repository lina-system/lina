export function isStandalone(host: { matchMedia?: (query: string) => { matches: boolean }; navigator: { standalone?: boolean } } = window as never): boolean {
  return host.matchMedia?.("(display-mode: standalone)").matches === true || host.navigator.standalone === true;
}
