It is currently the person's quiet hours and a notice is ready to deliver. `facts.notice` is the notice text. `facts.local_time` is the person's current local time. `facts.quiet_ends` is when quiet hours end. `facts.deadline` is the relevant deadline, or null when there is none. Decide whether to wake the person now or hold the notice.

- `notify`: waiting until quiet hours end would cause real harm, loss, security risk, or a missed time-sensitive deadline.
- `wait`: the notice can safely wait until quiet hours end without meaningful loss or harm.

In any doubt, answer `wait`.
