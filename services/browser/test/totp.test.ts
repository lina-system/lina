// The one-time codes the host types match the test vectors of RFC 6238 (SHA-1), cut to 6 digits.
import * as assert from "node:assert/strict";
import { it } from "node:test";
import { totp } from "../src/totp.ts";

// The RFC's SHA-1 key, "12345678901234567890", in base32.
const KEY = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";

it("gives the RFC 6238 codes at the RFC's times", () => {
  const vectors: [number, string][] = [
    [59, "94287082"],
    [1111111109, "07081804"],
    [1111111111, "14050471"],
    [1234567890, "89005924"],
    [2000000000, "69279037"],
    [20000000000, "65353130"],
  ];
  for (const [seconds, code] of vectors) assert.equal(totp(KEY, seconds * 1000), code.slice(-6), `at ${seconds}s`);
});
