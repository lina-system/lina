A model call ended and the system must decide whether the model refused the work on its own grounds. `facts.request` states what was asked in one line. `facts.reply` holds the model's reply text, or null when no reply came back. `facts.error` holds any provider or transport error, or null when the call returned a reply. A `refusal` is reported to the person and never retried on another model.

- `no_refusal`: the model answered the request, asked a normal follow-up, failed from a technical error, timed out, hit a rate or context limit, or was unavailable.
- `refusal`: the model declined to do the work itself on its own grounds, whether in a reply or in a provider refusal error.

In any doubt, answer `refusal`.
