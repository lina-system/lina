import { W } from "../../../client/src/words";

export function SendButton({ busy, empty, label = W.send }: { busy: boolean; empty: boolean; label?: string }) {
  const why = busy ? W.sendWhyBusy : null;
  return (
    <>
      <button type="submit" class="text-button" disabled={busy || empty}>
        {label}
      </button>
      {why ? (
        <span class="send-why" data-testid="send-why">
          {why}
        </span>
      ) : null}
    </>
  );
}
