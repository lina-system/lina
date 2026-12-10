# Web push

Web Push notifications use `LINA_PUSH_VAPID_PRIVATE_KEY` and RFC 8291/8292 encrypted payloads sent via HTTPS to allowed push-service hosts.

- **Tables**: `public.push_subscriptions` and `public.pushes`.
- **Validation**: rejects non-HTTPS endpoints, disallowed hosts, invalid P-256 keys, or malformed `auth` secrets.
- **Queries**: supports `todo:<id>` and `on_person` delivery targeting.
- **Lifecycle**: HTTP `404` or `410` from the push endpoint deletes the stale subscription automatically.
