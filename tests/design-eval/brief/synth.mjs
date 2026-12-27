// Tone-coded audio: text as a 16 kHz mono 16-bit PCM WAV that only decode() reads back. It gives the
// contract tests real audio files whose words are known, with no speech model and no recorded voice.
// Each UTF-8 byte is two 32 ms tones, one per nibble. Tone n sits on bin 20 + 6n of the 512-sample
// frame, so the 16 tones are orthogonal over a frame and one Goertzel pass per tone reads it exactly.

const RATE = 16000;
const FRAME = 512;
const AMPLITUDE = 16000;
const bin = (nibble) => 20 + 6 * nibble;

export function encode(text) {
  const bytes = new TextEncoder().encode(text);
  const samples = new Int16Array(bytes.length * 2 * FRAME);
  [...bytes].flatMap((b) => [b >> 4, b & 15]).forEach((nibble, i) => {
    const step = (2 * Math.PI * bin(nibble)) / FRAME;
    for (let t = 0; t < FRAME; t++) samples[i * FRAME + t] = Math.round(AMPLITUDE * Math.sin(step * t));
  });
  return wav(samples);
}

export function decode(file) {
  const samples = pcm(file);
  if (samples.length === 0 || samples.length % (2 * FRAME) !== 0) {
    throw new Error("its length is not a whole number of coded bytes");
  }
  const nibbles = [];
  for (let at = 0; at < samples.length; at += FRAME) {
    const power = Array.from({ length: 16 }, (_, n) => goertzel(samples, at, bin(n)));
    const best = power.indexOf(Math.max(...power));
    const total = power.reduce((a, b) => a + b, 0);
    if (power[best] < 0.9 * total) throw new Error(`frame ${at / FRAME} holds no single tone`);
    nibbles.push(best);
  }
  const bytes = Uint8Array.from({ length: nibbles.length / 2 }, (_, i) => (nibbles[2 * i] << 4) | nibbles[2 * i + 1]);
  return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
}

function goertzel(samples, at, k) {
  const coeff = 2 * Math.cos((2 * Math.PI * k) / FRAME);
  let [s1, s2] = [0, 0];
  for (let t = 0; t < FRAME; t++) [s1, s2] = [samples[at + t] + coeff * s1 - s2, s1];
  return s1 * s1 + s2 * s2 - coeff * s1 * s2;
}

function wav(samples) {
  const data = Buffer.from(samples.buffer);
  const head = Buffer.alloc(44);
  head.write("RIFF", 0);
  head.writeUInt32LE(36 + data.length, 4);
  head.write("WAVEfmt ", 8);
  head.writeUInt32LE(16, 16);
  head.writeUInt16LE(1, 20);
  head.writeUInt16LE(1, 22);
  head.writeUInt32LE(RATE, 24);
  head.writeUInt32LE(RATE * 2, 28);
  head.writeUInt16LE(2, 32);
  head.writeUInt16LE(16, 34);
  head.write("data", 36);
  head.writeUInt32LE(data.length, 40);
  return Buffer.concat([head, data]);
}

function pcm(file) {
  const ok =
    file.length >= 44 &&
    file.toString("latin1", 0, 4) === "RIFF" &&
    file.toString("latin1", 8, 16) === "WAVEfmt " &&
    file.readUInt16LE(20) === 1 &&
    file.readUInt16LE(22) === 1 &&
    file.readUInt32LE(24) === RATE &&
    file.readUInt16LE(34) === 16 &&
    file.toString("latin1", 36, 40) === "data" &&
    file.readUInt32LE(40) === file.length - 44;
  if (!ok) throw new Error(`it is not a ${RATE} Hz mono 16-bit PCM WAV`);
  const data = file.subarray(44);
  return new Int16Array(data.buffer.slice(data.byteOffset, data.byteOffset + data.length));
}
