An action failed and the system must decide whether retrying the same call later is likely to succeed or whether the failure will persist until something changes. `facts.tried` describes what was attempted. `facts.error` holds the error text. `facts.attempts` gives how many times it has failed so far.

- `lasting`: the error stems from bad input, a missing resource, a denied permission, an invalid credential, a wrong argument, or a failure that keeps repeating with no sign of clearing. In doubt, answer `lasting`.
- `passing`: the error comes from a temporary condition likely to clear on a retry, such as a busy service, rate limit, timeout, dropped connection, or brief maintenance window.
