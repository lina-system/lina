import assert from 'node:assert/strict';
import { test } from 'node:test';
import { contrast, launchOptions, refusal, summarize } from './measure.mjs';

test('equal values join across views and the most used comes first', () => {
  const kinds = summarize([
    { name: '390-light', records: [{ kind: 'size', value: '14px', amount: 10, at: 'p' }, { kind: 'size', value: '16px', amount: 30, at: 'h1' }] },
    { name: '1440-light', records: [{ kind: 'size', value: '14px', amount: 50, at: 'small' }] },
  ]);
  assert.deepEqual(kinds.size, [
    { value: '14px', amount: 60, views: ['390-light', '1440-light'], example: 'p' },
    { value: '16px', amount: 30, views: ['390-light'], example: 'h1' },
  ]);
});

test('one text colour on two backgrounds stays two pairs', () => {
  const pair = (on) => ({ kind: 'pair', value: '#ffffff', amount: 1, at: 'p', on, large: false });
  const { pair: pairs } = summarize([{ name: '390-light', records: [pair('#000000'), pair('#ffff00'), pair(null)] }]);
  assert.deepEqual(pairs.map((p) => p.contrast), [21, 1.07, null]);
});

test('contrast follows the WCAG formula, as drawn for see-through text, and says nothing over a see-through background', () => {
  assert.equal(contrast('#767676', '#ffffff'), 4.54);
  assert.equal(contrast('#0000001a', '#ffffff'), 1.26);
  assert.equal(contrast('#000000', '#ffffff80'), null);
});

test('a page that hides its design is refused, never an empty design', () => {
  const page = { status: 200, signIn: false, captcha: false, chars: 900 };
  assert.equal(refusal(page), null);
  assert.match(refusal({ ...page, status: 403 }), /403/);
  assert.match(refusal({ ...page, signIn: true }), /sign-in/);
  assert.match(refusal({ ...page, captcha: true }), /CAPTCHA/);
  assert.match(refusal({ ...page, chars: 3 }), /almost no text/);
});

test('in a run the browser has no way out but the gate', () => {
  assert.deepEqual(launchOptions({}), {});
  const { proxy, args, chromiumSandbox } = launchOptions({ HTTPS_PROXY: 'http://127.0.0.1:4100' });
  assert.deepEqual(proxy, { server: 'socks5://127.0.0.1:4100', bypass: '<-loopback>' });
  assert.ok(args.includes('--host-resolver-rules=MAP * ~NOTFOUND , EXCLUDE 127.0.0.1'));
  assert.equal(chromiumSandbox, true);
});
