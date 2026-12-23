import { useEffect, useState } from "preact/hooks";
import type { PairingStarted } from "../../../../client/src/api/client";
import { nowSeconds } from "../../../../client/src/data/source";
import { SETTINGS_WORD as S } from "../../../../client/src/settings-words";
import { span } from "../../../../client/src/time";
import { CODE_WORD, SEP, W } from "../../../../client/src/words";
import { KoreanInput } from "../../korean-input";
import { pairAddress } from "../../pair-link";
import { useActions } from "../../ui/actions";
import { useApp } from "../../ui/parts";
import { QrCode } from "../../ui/qr-code";
import { type FormAction, NodeForm } from "../nodes";
import { writeError } from "../write-error";

type Offer = PairingStarted & { readonly until: number };

export function PairSheet({ onClose }: { onClose: () => void }) {
  const { store, now } = useApp(), actions = useActions();
  const [name, setName] = useState(""), [offer, setOffer] = useState<Offer | null>(null), [redeemed, setRedeemed] = useState<string | null>(null);
  const [busy, setBusy] = useState(false), [error, setError] = useState<string>(), [copied, setCopied] = useState(false), text = name.trim();
  // The list names redeemed pairings alone. Once it named this offer the code is spent, whatever a later list says.
  const listed = offer !== null && (store.get("pairings")?.pairings ?? []).some((pairing) => pairing.id === offer.id);
  useEffect(() => { if (listed) setRedeemed(offer.id); }, [listed, offer]);
  const step = !offer ? "naming" : listed || redeemed === offer.id ? "joined" : now >= offer.until ? "late" : "invited";

  const start = async () => {
    if (!text || busy) return;
    setBusy(true); setError(undefined);
    const asked = nowSeconds(), result = await store.write((source) => source.startPairing(text), { refresh: false });
    if (result.ok) setOffer({ ...result.data, until: asked + result.data.expires_in }); else setError(writeError("pair", result));
    setBusy(false);
  };
  const remove = async () => {
    if (!offer || busy) return;
    setBusy(true); setError(undefined);
    const result = await store.write((source) => source.removePairing(offer.id), { refresh: false });
    if (result.ok) { actions.note(S.unpaired(offer.name)); return onClose(); }
    setError(writeError("pair", result)); setBusy(false);
  };
  const copy = () => void navigator.clipboard?.writeText(pairAddress(offer!.code)).then(() => { setCopied(true); window.setTimeout(() => setCopied(false), 1500); });
  const action: FormAction = {
    naming: { word: S.pairStart, disabled: !text || busy, run: () => void start(), testid: "pair-start" },
    invited: { word: copied ? CODE_WORD.copied : W.copyLink, disabled: false, run: copy, testid: "pair-copy" },
    late: { word: S.pairAgain, disabled: busy, run: () => void start(), testid: "pair-start" },
    joined: { word: S.unpair, disabled: busy, run: () => void remove(), testid: "pair-remove", danger: true },
  }[step];
  return (
    <NodeForm title={S.pair} testid="pair-sheet" step={step} onClose={onClose} busy={busy} error={error} action={action}>
      {!offer ? <KoreanInput label={S.pairName} placeholder={S.example.device} value={name} onValue={setName} onEnter={() => void start()} disabled={busy} autoFocus />
        : <>
          {step === "invited" ? <QrCode text={pairAddress(offer.code)} label={S.pairQr} /> : null}
          <p class="settings-sheet-text" role="status" data-testid={step === "joined" ? "pair-done" : "pair-state"}>{[offer.name, step === "joined" ? S.paired : step === "late" ? S.pairLate : W.nodeValid(span(offer.expires_in))].join(SEP)}</p>
        </>}
    </NodeForm>
  );
}
