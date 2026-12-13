Check whether a number in a drafted statement matches its source passage. `facts.claim` is the statement with the number. `facts.source` is the passage it draws from.

- `matches`: the number in `facts.claim` has the same value, period, and subject as `facts.source`. Unit conversions, wording changes, and reasonable rounding that keep the same value are `matches`.
- `differs`: the number has a different value, refers to a different time period or item, confuses two figures, or is not supported by `facts.source`. In any doubt, answer `differs`.
