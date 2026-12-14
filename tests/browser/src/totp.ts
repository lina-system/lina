// RFC 6238 time-based one-time passwords (HMAC-SHA-1, 30 second steps, 6 digits), shared by the fixtures that
// check a code and by the reference sign-in that makes one.

import { createHmac } from "node:crypto";

const ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
const STEP_MS = 30_000;

export function base32Decode(secret: string): Buffer {
  let bits = "";
  for (const c of secret.replace(/=+$/, "").toUpperCase()) {
    const value = ALPHABET.indexOf(c);
    if (value < 0) throw new Error("not a base32 secret");
    bits += value.toString(2).padStart(5, "0");
  }
  const bytes: number[] = [];
  for (let i = 0; i + 8 <= bits.length; i += 8) bytes.push(parseInt(bits.slice(i, i + 8), 2));
  return Buffer.from(bytes);
}

/** A random base32 secret of `length` characters, built from a hex token so a seed fixes it. */
export function secretFromToken(hex: string): string {
  return Array.from(hex, (c) => ALPHABET[parseInt(c, 16) * 2 % 32]).join("");
}

export function totp(secret: string, atMs = Date.now()): string {
  const counter = Buffer.alloc(8);
  counter.writeBigUInt64BE(BigInt(Math.floor(atMs / STEP_MS)));
  const mac = createHmac("sha1", base32Decode(secret)).update(counter).digest();
  const offset = mac[mac.length - 1]! & 0x0f;
  const binary = mac.readUInt32BE(offset) & 0x7fffffff;
  return String(binary % 1_000_000).padStart(6, "0");
}

/** True when `code` is valid now, allowing one step of clock skew either way. */
export function totpValid(secret: string, code: string, atMs = Date.now()): boolean {
  return [-1, 0, 1].some((skew) => totp(secret, atMs + skew * STEP_MS) === code);
}
