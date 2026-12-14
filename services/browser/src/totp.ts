// RFC 6238 time-based one-time passwords: HMAC-SHA-1 over 30 second steps, 6 digits, from a base32 secret.
import { createHmac } from "node:crypto";

const ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
const STEP_MS = 30_000;

function base32(secret: string): Buffer {
  let bits = "";
  for (const c of secret.replace(/[\s=]+/g, "").toUpperCase()) {
    const value = ALPHABET.indexOf(c);
    if (value < 0) throw new Error("the one-time secret is not base32");
    bits += value.toString(2).padStart(5, "0");
  }
  const bytes: number[] = [];
  for (let i = 0; i + 8 <= bits.length; i += 8) bytes.push(parseInt(bits.slice(i, i + 8), 2));
  return Buffer.from(bytes);
}

export function totp(secret: string, atMs = Date.now()): string {
  const counter = Buffer.alloc(8);
  counter.writeBigUInt64BE(BigInt(Math.floor(atMs / STEP_MS)));
  const mac = createHmac("sha1", base32(secret)).update(counter).digest();
  const offset = mac[mac.length - 1]! & 0x0f;
  return String((mac.readUInt32BE(offset) & 0x7fffffff) % 1_000_000).padStart(6, "0");
}

/** Milliseconds until the current code expires. */
export const msLeft = (atMs = Date.now()) => STEP_MS - (atMs % STEP_MS);
