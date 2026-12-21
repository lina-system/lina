import assert from "node:assert/strict";
import { test } from "node:test";

import { decode, encode } from "./synth.mjs";

test("tone-coded audio reads back as the text it was made from", () => {
  for (const text of ["Move the review to nine.", "회의는 화요일로 옮깁니다.", "a"]) {
    const audio = encode(text);
    assert.equal(audio.toString("latin1", 0, 4), "RIFF");
    assert.equal(decode(audio), text);
  }
});

test("a file that is not tone-coded audio is refused with the reason", () => {
  assert.throws(() => decode(Buffer.from("RIFF\0\0\0\0not audio at all")), /not a 16000 Hz mono 16-bit PCM WAV/);

  const noise = encode("ab");
  for (let at = 44; at < noise.length; at += 2) noise.writeInt16LE(Math.round(Math.sin(at * 7.1) * 9000), at);
  assert.throws(() => decode(noise), /holds no single tone/);

  assert.throws(() => decode(encode("abc").subarray(0, 44 + 512 * 2 * 3 - 2)), /not a 16000 Hz/);
});
