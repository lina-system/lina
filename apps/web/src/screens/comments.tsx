import { W } from "../../../client/src/words";

export function SendButton({ busy, empty }: { busy: boolean; empty: boolean }) {
  const why = busy ? W.sendWhyBusy : null;
  return (
    <>
      <button type="submit" class="text-button" disabled={busy || empty}>
        {W.send}
      </button>
      {why ? (
        <span class="send-why" data-testid="send-why">
          {why}
        </span>
      ) : null}
    </>
  );
}
