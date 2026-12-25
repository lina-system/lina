// Messages that leave the experiment. Each goes out at most once, whatever happens to the process.
import { digest } from '../shared/runner.mjs';
import { check, updateAccount } from './account.mjs';

/**
 * The effect is saved before it is sent. If the process dies in between, nobody knows whether it arrived,
 * so it stays `unknown` for a person to look at and is never sent again.
 */
export async function tell(project, { to, says }, receiver) {
  check(['127.0.0.1', '[::1]'].includes(new URL(receiver).hostname), 'this prototype sends only to a receiver on this computer');
  check(to && says, 'a message needs a recipient and words');
  const key = digest({ to, says });
  let earlier;
  updateAccount(project, ({ experiment: { effects } }) => {
    earlier = effects.find((effect) => effect.key === key);
    if (!earlier) effects.push({ key, to, says, state: 'sending' });
  });
  if (earlier) return { sent: false, state: earlier.state === 'sending' ? 'unknown' : earlier.state };
  const reply = await fetch(receiver, {
    method: 'POST', redirect: 'error', headers: { 'content-type': 'application/json', 'idempotency-key': key },
    body: JSON.stringify({ to, says }),
  });
  const state = reply.ok ? 'sent' : 'refused';
  updateAccount(project, ({ experiment: { effects } }) => { effects.find((effect) => effect.key === key).state = state; });
  return { sent: reply.ok, state };
}
