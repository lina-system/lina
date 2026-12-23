# Domain strings and hybrid signatures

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
| `lina.envelope-body.v1` | AAD | The body of data encrypted at rest (#2147) |
| `lina.envelope-key.v1` | AAD | The wrapped data key of data encrypted at rest (#2147) |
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

## Contexts without a LINA string

- **Defined by a standard.** Web push uses the `info` strings of RFC 8291 and RFC 8188 and signs a VAPID token (RFC 8292). S3 addresses use AWS Signature Version 4. MCP sign-in uses PKCE (RFC 7636). One-time codes follow RFC 6238. The agent runtime signs DPoP proofs (RFC 9449). The node's outbound gate signs X.509 certificates. A LINA string would break each of them.
- **End reports.** A node and the core each seal [end reports](nodes.md) with AES-256-GCM under a key of their own, and the AAD names the report. A node later seals the state of the report's check under the same key and name. Sealed reports are on disk and in the database, so the format stays until #2147 moves them to the envelope and can still read the old ones.
- **The agent runtime's stored credentials.** `agent-runtime/packages/ai/src/auth/credential-cipher.ts` derives its keys with the HKDF info `omp credential v1`, which it has from upstream. Stored rows depend on it.
- **Plain checksums and lookup keys.** SHA-256 of a file, page, message or token identifies bytes. No key is involved, and stored rows depend on the values.
