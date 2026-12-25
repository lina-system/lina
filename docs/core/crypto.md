# Domain strings, hybrid signatures and data at rest

> Architecture: [Authority and recovery](../ARCHITECTURE.md#authority-and-recovery)

Everything LINA itself signs, seals, or authenticates with a key names its purpose, except the [contexts listed at the end](#contexts-without-a-lina-string). A signature or ciphertext made for one purpose is refused for another, even under the same key. The strings live in `core/src/platform/crypto/domain.rs`. A test compares that registry with the list below.

## Domain strings

A string has the form `lina.<purpose>.v<N>`. The four `lina-<purpose>-v<N>` strings are older. They stay as they are because #1223 fixed the first two and stored hashes contain the other two.

| String | Used as | Used by |
| --- | --- | --- |
| `lina-release-v1` | Message prefix, empty ML-DSA context | Release manifests (#1223) |
| `lina-keyset-v1` | Message prefix, empty ML-DSA context | Statements that change the release keys (#1223) |
| `lina.vault-checkpoint.v1` | Message prefix and ML-DSA context | The signed head of the vault's record chain (#2151) |
| `lina.vault-record.v1` | Hash prefix | Each record of the vault's chain (#2137) |
| `lina.vault-record-anchor.v1` | Hash prefix | The rows that were there before the chain began (#2137) |
| `lina.envelope-body.v1` | AAD | The body of an [envelope](#data-at-rest) |
| `lina.envelope-key.v1` | AAD | The wrapped data key of an [envelope](#data-at-rest) |
| `lina.key-delivery.v1` | HPKE info | A key or sign-in value sealed to another device (#2150) |
| `lina.large-file-address.v1` | HMAC prefix | Addresses of the [built-in large-file store](storage.md#built-in-transfers) |
| `lina.mcp-bearer.v1` | HMAC prefix | The bearer an engine sends to the local [MCP sign-in](mcp.md) proxy |
| `lina.mcp-replay.v1` | AAD | A request body that the same proxy keeps on disk for a retry |
| `lina.source-preview.v1` | HMAC prefix | References to saved web pages that a person can quote |
| `lina-agent-skill-v1` | Hash prefix | The stored content hash of an agent's skill version |
| `lina-private-kit-v1` | Hash prefix | The stored content hash of a private kit version |

Rows that name an open issue reserve the string for it. That issue brings the code that uses it.

To add a context:

1. Add a variant to `Domain` and a row here, in the same order.
2. As a prefix, write the string, one NUL byte, then the data. The NUL keeps `v1` from being the start of `v10`. The two vault hashes define their own layout after the string (#2137).
3. For another algorithm or layout, add a string with the next version. Never change or reuse a string that something was made with.

## Hybrid signatures

`core/src/platform/crypto/sign.rs` signs with Ed25519 and ML-DSA-65 (FIPS 204, pure mode) from `aws-lc-rs`. Both keys sign the same bytes: the domain string, one NUL, and the message. A signature is valid only when both halves verify. No setting accepts one half.

- **Context.** The ML-DSA context is the domain string. It is empty for `lina-release-v1` and `lina-keyset-v1` only, as #1223 defines.
- **Format.** In JSON a signature is an array of exactly two entries, `ed25519` and then `ml-dsa-65`. Each entry is `{"alg", "key_id", "bytes"}`, with `bytes` in padded base64. An entry in another form, or a missing, extra, repeated or unknown entry or field, does not parse. The verifier refuses reordered entries and a key id other than its own.
- **Keys.** A signer takes PKCS#8 private keys and a verifier takes raw public keys. The caller names each key's id and decides which keys to trust.
- **Library.** The context functions need the `unstable` feature of `aws-lc-rs`, so their API can change in a minor release. `Cargo.lock` fixes the version.

## Data at rest

`core/src/platform/crypto/envelope.rs` seals bytes into one versioned envelope. Nothing stored uses it yet: the vault store (#2140), OAuth grant files, node state and end reports move to it in #2147.

| Part | Bytes | Content |
| --- | --- | --- |
| `version` | 1 | `1`. Never `0x7b`, the first byte of the older JSON files |
| `suite` | 1 | `1`: AES-256-GCM for the body and the data key |
| `key_id` | 16 | The key-encryption key's random id |
| `epoch` | 4 | Which generation of that key |
| `nonce` | 12 | For the body |
| `wrapped_dek` | 60 | A nonce of its own (12), the encrypted data key (32) and its tag (16) |
| `ciphertext` | as long as the body | |
| `tag` | 16 | For the body |

Numbers are big endian. Each seal makes a new random data key and new nonces.

- **Body AAD:** `lina.envelope-body.v1`, NUL, version, suite, then the place.
- **Data key AAD:** `lina.envelope-key.v1`, NUL, version, suite, key id, epoch, then the place.
- **The place:** the area's number (1 byte: 1 vault item, 2 OAuth grant, 3 node state, 4 end report, 5 a vault's root key), the owner and the object, each after its length (8 bytes), and the revision (8 bytes). The envelope does not hold it. Whoever opens an envelope names the place they expect, so a copy elsewhere is refused.

The body's AAD leaves out the key id and epoch. A rotation can therefore replace the header and leave the body's nonce, ciphertext and tag as they are.

**Rotation** has one order, in `rotate`: write with the new key while both open, wrap each remaining data key anew and check it, then take the older keys out of use. It keeps no state of its own. After a stop at any point the same call goes on, unless a rotation to another key has finished since: a key taken out of use never becomes the current one again. An envelope that cannot be wrapped anew ends the rotation, and the older keys stay in use. If another key becomes the current one meanwhile, the rotation fails and leaves the rest to the newer one. The store has to check that in one step with each replaced header and with the retirement, and every writer has to hold the same lock from choosing the key until its envelope is stored. If an envelope under an older key turns up after the last search, the rotation fails too and retires nothing. A rotation covers only envelopes wrapped by the keys it replaces, so not a root key sealed under its recovery key.

What it does not do:

- An older envelope put back whole opens for a caller that asks for its revision. The current revision has to be known from outside the envelope.
- The key id, the epoch and the body's length are readable without a key.
- It neither makes nor stores a key-encryption key. A missing key store is an error of its own. A key on the same disk as the data does not protect against someone who can read that disk.
- A rotation keeps each data key. Whoever had an older key and a header wrapped with it can still read that revision and, with write access to the store, replace its body. After a leak, seal the objects again.
- A rotation finds what is left by the key name in the header, which nothing vouches for until the envelope is opened. An envelope whose stored name was changed or damaged is passed over, and it cannot be repaired once the older key is gone.
- A backup from before a rotation needs the older key. Whoever keeps the keys decides how long that one is kept.
- One key-encryption key may wrap at most 2^32 data keys (NIST SP 800-38D, random 96-bit nonces). Nothing counts them.

## Contexts without a LINA string

- **Defined by a standard.** Web push uses the `info` strings of RFC 8291 and RFC 8188 and signs a VAPID token (RFC 8292). S3 addresses use AWS Signature Version 4. MCP sign-in uses PKCE (RFC 7636). One-time codes follow RFC 6238. The agent runtime signs DPoP proofs (RFC 9449). The node's outbound gate signs X.509 certificates. An owner's passkey signs a WebAuthn challenge, which the core checks. A LINA string would break each of them.
- **End reports.** A node and the core each seal [end reports](nodes.md) with AES-256-GCM under a key of their own, and the AAD names the report. A node later seals the state of the report's check under the same key and name. Sealed reports are on disk and in the database, so the format stays until #2147 moves them to the envelope and can still read the old ones.
- **The agent runtime's stored credentials.** `agent-runtime/packages/ai/src/auth/credential-cipher.ts` derives its keys with the HKDF info `omp credential v1`, which it has from upstream. Stored rows depend on it.
- **Plain checksums and lookup keys.** SHA-256 of a file, page, message or token identifies bytes. No key is involved, and stored rows depend on the values.
