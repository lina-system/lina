import { useEffect, useState } from "preact/hooks";
import type { Lookup } from "../../../client/src/data/desk-versions";
import type { DeskFile, ReadResult } from "../../../client/src/data/source";
import { useApp } from "../ui/parts";

export function useFileLookup(repo: string | undefined, path: string, file: DeskFile | null) {
  const { store } = useApp();
  const [lookup, setLookup] = useState<{ file: DeskFile; result: ReadResult<Lookup> }>(), [reads, setReads] = useState(0), [again, setAgain] = useState(false);
  useEffect(() => {
    if (!repo || !file?.ok) return;
    const abort = new AbortController();
    void store.source.deskLookup(repo, path, abort.signal).then((result) => {
      if (abort.signal.aborted) return;
      setAgain(false);
      if (result.kind === "failed" && result.denied) store.credentialRefused();
      if (result.kind === "data" && (result.data.repo !== repo || result.data.path !== path)) return;
      setLookup({ file, result });
    });
    return () => abort.abort();
  }, [store, repo, path, file, reads]);
  return { lookup: lookup?.file === file ? lookup.result : undefined, again, retry: () => { setAgain(true); setReads(reads + 1); } };
}
