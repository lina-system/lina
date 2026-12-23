# Key exchange on LINA's links

[Server operations](README.md) · [Secrets](../core/secrets.md) · [Nodes](../core/nodes.md)

Traffic recorded today can be read later if its key exchange is broken. A hybrid key exchange adds ML-KEM-768 to X25519, and the traffic stays safe while either one holds. This page says which links can use it. Source links are pinned to the revision of `main` that was read on 2026-12-23.

## Rule for vault deliveries

**Do not send vault values over a path marked required until that path is verified in your installation.** Until then, queue no task that names a vault item. LINA does not enforce this: the core hands the values to whichever node claims the run, and no path refuses a classical exchange today.

| Mark | Meaning |
| --- | --- |
| Required | Vault values, or a credential that gives access to them, can travel here. The path must use the hybrid exchange, and is not used for vault values until verified. |
| Compatible | The path uses the hybrid exchange when both ends support it and falls back to a classical one without a warning. |
| Unknown | One end depends on the installation or on a service the person chooses, and has not been checked. |

## Paths

The core serves [plain HTTP](https://github.com/lina-system/lina/blob/c6a85b0fb3684685c255ac0d3a6e331c8d4ffe04/core/src/adapters/serve.rs#L510-L514) and has no TLS of its own. "Core front" below means what stands before it: nothing, so only the private network encrypts the link, or an HTTPS proxy such as `tailscale serve`.

| Path | Where TLS ends | Private network | Plaintext after a proxy | On `main` today | Mark |
| --- | --- | --- | --- | --- | --- |
| Node to core: join, polls, results, model calls | At the core front. With no proxy there is no TLS. | Yes, if the node joined with a private address. Both ends need v1.106. | Proxy to core | A poll's answer can hand over a run together with its [vault values](https://github.com/lina-system/lina/blob/c6a85b0fb3684685c255ac0d3a6e331c8d4ffe04/core/src/adapters/serve/node.rs#L939-L947) in base64, which is not encryption. All of these calls use the [same address and client](https://github.com/lina-system/lina/blob/c6a85b0fb3684685c255ac0d3a6e331c8d4ffe04/services/node/src/protocol.rs#L320-L345). Worker [model calls](https://github.com/lina-system/lina/blob/c6a85b0fb3684685c255ac0d3a6e331c8d4ffe04/services/node/src/protocol.rs#L547-L549) also go through the core. The node-to-core session itself has not been observed. | **Required** |
| App to core | At the core front | Yes, if the app opens a private address. Every phone and computer needs v1.106. | Proxy to core | A value the person types to have it [stored in the vault](https://github.com/lina-system/lina/blob/c6a85b0fb3684685c255ac0d3a6e331c8d4ffe04/core/src/adapters/tools/secrets.rs#L122-L123) travels here. The app uses the [address it was opened at](https://github.com/lina-system/lina/blob/c6a85b0fb3684685c255ac0d3a6e331c8d4ffe04/apps/client/src/data/http-source.ts#L37-L43). No app session was observed, on a computer or a phone. | **Required** |
| Helper | At the core front. Its local commands use a Unix socket and no network. | Depends on `LINA_CORE_URL` | Proxy to core | It contacts the core only when [an address and token are set](https://github.com/lina-system/lina/blob/c6a85b0fb3684685c255ac0d3a6e331c8d4ffe04/services/helper/macos/app/Sources/HelperApp/main.swift#L20-L34). | Unknown |
| Model gateway | At the gateway, if its address is HTTPS | Depends on `MAGPIE_BASE_URL` | The default is [plain HTTP on loopback](https://github.com/lina-system/lina/blob/c6a85b0fb3684685c255ac0d3a6e331c8d4ffe04/core/src/main.rs#L290). The gateway opens its own connection to the model provider. | Classical, if HTTPS | Unknown |
| OAuth for MCP servers | At the provider | No, for a public server | Engine to the core's [sign-in proxy](https://github.com/lina-system/lina/blob/c6a85b0fb3684685c255ac0d3a6e331c8d4ffe04/core/src/permissions/mcp_oauth/proxy.rs#L127), on loopback | Classical. A public server [must use HTTPS](https://github.com/lina-system/lina/blob/c6a85b0fb3684685c255ac0d3a6e331c8d4ffe04/core/src/permissions/mcp_oauth/ssrf.rs#L112-L114). A private one may use HTTP. | Unknown |
| Object storage | At the store, if its address is HTTPS. The built-in store has no link of its own and uses the node or app path. | Depends on `--large-files` and `--large-files-app` | Depends on the store | Classical from the core and nodes, if HTTPS. Nodes and apps [connect to an external store directly](https://github.com/lina-system/lina/blob/c6a85b0fb3684685c255ac0d3a6e331c8d4ffe04/storage/src/large_files.rs#L718-L728). | Unknown |
| Push | At the push service | No | None in LINA | Classical until #1224, whatever the push service supports. [HTTPS only](https://github.com/lina-system/lina/blob/c6a85b0fb3684685c255ac0d3a6e331c8d4ffe04/core/src/adapters/serve/push.rs#L122-L137). The push service cannot read the message, but its own encryption also uses a classical exchange. | Compatible |

## Private network

Tailscale adds ML-KEM-768 to its handshake when [both devices run v1.106 or later](https://tailscale.com/docs/concepts/post-quantum-cryptography). If either is older, the two use the standard handshake. This is Tailscale's own WireGuard handshake, not the TLS group X25519MLKEM768, but it protects recorded traffic in the same way.

The checks on 2026-12-23 found both kinds in one private network: hybrid sessions between machines on v1.106, and a classical one with a machine on an older client. They were seen from a single computer, which cannot see a session between two other machines. Check each pair.

An HTTPS proxy adds a TLS layer inside this one. The key exchange of that inner layer was not checked.

## Outbound HTTPS

The core, node and storage clients use [rustls with ring](https://github.com/lina-system/lina/blob/c6a85b0fb3684685c255ac0d3a6e331c8d4ffe04/core/Cargo.toml#L127-L128). In the locked version, ring offers only X25519, P-256 and P-384, so these calls are classical whatever the server supports. [#1224](https://github.com/lina-system/lina/issues/1224) moves them to aws-lc-rs, which offers X25519MLKEM768 first and still accepts a classical answer. It does not change the core's listener or the Helper.

The Helper uses Apple's `URLSession`. From macOS 26, Apple's TLS connections [offer X25519MLKEM768](https://support.apple.com/en-us/122756).

Of the push services the core allows, one host each for Google (FCM), Apple and Mozilla negotiated X25519MLKEM768 on 2026-12-23. The one Windows host tried refused a hybrid-only offer and chose X25519 when both were offered. After #1224, expect a hybrid exchange with the first three.

A worker's own HTTPS calls, which can carry a vault value to the service it belongs to, leave through the [node's outbound gate](https://github.com/lina-system/lina/blob/c6a85b0fb3684685c255ac0d3a6e331c8d4ffe04/services/node/src/outbound.rs#L550-L564). That gate also uses ring until #1224.

## Verify a path

These commands change nothing.

**Private network (node, app, and Helper paths).** On the node, or on the computer that runs the app or Helper:

1. Confirm that the address it uses for the core is on the private network.
2. While it is connected to the core, run `tailscale status --verbose` (v1.106.4 or later) and find the core's line.
3. [`hybrid-pq`](https://tailscale.com/docs/reference/tailscale-cli) on that line means the session uses ML-KEM-768. If the line is `active` without it, check that a session exists: `tailscale status --json` reports `Protocol` as `wg-v1-ts-pqh-v1` for hybrid and `wg-v1` for classical. An empty value proves nothing.
4. If a proxy stands before the core, confirm that it runs on the core's machine and connects over loopback. Otherwise the plaintext segment crosses a network.

A node is verified when all of these hold for its session with the core. Check again after either machine changes its client or address. For a phone, run the check on the core's machine and read the phone's line.

**HTTPS services (gateway, OAuth, object storage).** With OpenSSL 3.5 or later:

```sh
openssl s_client -connect <host>:443 -servername <host> -groups X25519MLKEM768 -brief </dev/null
```

`Negotiated TLS1.3 group: X25519MLKEM768` means the server supports it. A handshake failure means it does not. This tests the server only: LINA's own calls stay classical until #1224.
