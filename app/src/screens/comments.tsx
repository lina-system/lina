import { W } from "../words";

/** 보내기, and while the last one is on its way one line beside it saying so (lina-app#142); an empty field only dims it. */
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
