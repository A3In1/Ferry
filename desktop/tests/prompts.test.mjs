import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import test from 'node:test';

const { promptQueue, PROMPT_LIFE, PROMPT_SETTLE } = createRequire(import.meta.url)('../ui/prompts.js');

/** A queue with a clock and timers the test moves by hand. */
function fake() {
  const f = { at: 0, shown: [], timers: new Map(), id: 0 };
  f.q = promptQueue({
    show: (x) => f.shown.push(x),
    close: () => {},
    now: () => f.at,
    later: (fn, ms) => { f.timers.set(++f.id, [f.at + ms, fn]); return f.id; },
    cancel: (id) => f.timers.delete(id),
  });
  f.move = (ms) => {
    f.at += ms;
    for (const [id, [when, fn]] of [...f.timers]) if (when <= f.at) { f.timers.delete(id); fn(); }
  };
  return f;
}

test('a second question waits for the first and gets its own answer', async () => {
  const f = fake();
  const code = f.q.ask('pairing code', PROMPT_LIFE);
  const offer = f.q.ask('files from a stranger', PROMPT_LIFE);
  assert.deepEqual(f.shown, ['pairing code']);
  f.move(PROMPT_SETTLE);
  f.q.answer(true);
  assert.equal(await code, true);
  assert.deepEqual(f.shown, ['pairing code', 'files from a stranger']);
  f.q.answer(true); // the second half of a double click
  f.move(PROMPT_SETTLE);
  f.q.answer(false);
  assert.equal(await offer, false);
});

test('a question nobody answers in time is a no, also while it waits', async () => {
  const f = fake();
  const a = f.q.ask('a', PROMPT_LIFE);
  const b = f.q.ask('b', PROMPT_LIFE);
  f.move(PROMPT_LIFE);
  assert.equal(await a, false);
  assert.equal(await b, false);
  assert.deepEqual(f.shown, ['a'], 'b was too old to show');
  f.q.answer(true); // nothing to answer
  const c = f.q.ask('c');
  f.q.dismiss();
  assert.equal(await c, false);
});
