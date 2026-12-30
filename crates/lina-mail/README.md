# lina-mail

Sends an approved mail from one account over SMTP and looks it up in the account's folder of sent mail over IMAP.
`MailAccount::send` and `MailAccount::find` are made for the methods of the same names in
[`RuntimeBackend`](../lina-api/src/backend.rs). [`lina-core up`](../../apps/lina-core/README.md#mail) uses them when its
config names an account.

## Account file

A JSON file with the permissions `0600`. The file is refused when anyone but its owner has access, when a field is
unknown or missing, and when a value is damaged. No error shows what is in it.

```json
{
  "sender": "owner@example.com",
  "username": "owner@example.com",
  "password": "an app password",
  "smtp": {"host": "smtp.example.com", "port": 465, "tls": "implicit"},
  "imap": {"host": "imap.example.com", "port": 993, "tls": "implicit"}
}
```

- `sender` is the address the mail comes from and the account that an approval names.
- `tls` is `implicit` or `starttls`. Certificates are checked against the root certificates built into the program.
  `none` works only with a loopback address such as `127.0.0.1`.
- `sent_folder` is optional. Without it, the folder that the server marks as `\Sent` is used. Write the name as the IMAP
  server lists it, for example `&vPSwuA-` and not its Korean form.

Give `MailAccount::secrets` to `lina_api::Secrets`, so that no text that leaves the core shows the password.

## What a result means

| What happened | Result of `send` |
| --- | --- |
| The content is not what was approved, or cannot be written so that it reads back the same | Not sent |
| Connecting, TLS, the sign-in or a recipient failed | Not sent, for all recipients |
| The server answered the content with 4xx or 5xx | Not sent |
| The connection ended or the time ran out after the content began to leave | `OutcomeUnknown` |
| The server took the mail, and it is in the folder of sent mail as approved | Sent |
| The server took the mail, and the folder does not show it as approved | `OutcomeUnknown` |

The core repeats the lookup of an unknown send. `find` answers:

- **`Accepted`** when exactly one mail has the `Message-ID` of the attempt and the same sender, recipients, subject, body
  and files (name, type and SHA-256). The body must still be plain text.
- **`Altered`** when that one mail has other content. The core then neither repeats the send nor completes it.
- **`Inconclusive`** when there is no such mail, more than one, or one from another sender. It never answers
  `NotAccepted`, because a provider can store a sent mail late or not at all.

The search on an IMAP server also finds a `Message-ID` that only contains the wanted one, so every mail it finds is read
and compared. The folder is opened with `EXAMINE` and read with `BODY.PEEK`, which changes nothing in it.

**A mail in the folder of sent mail is not proof that it arrived.** It shows that the provider stored it as sent. A bounce
can still come back.

The crate never writes to the folder. With a provider that stores no copy of what comes in over SMTP, every send stays
unknown until the owner confirms it.
