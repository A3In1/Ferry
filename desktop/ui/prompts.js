// Questions one at a time (pairing codes, files from strangers, unlock keys). A second question
// waits until the first is answered, so a click is never about something else than what was read;
// and a question that has just appeared ignores clicks for a moment, so one meant for the question
// before it doesn't answer it. No DOM here: desktop/tests/prompts.test.mjs runs this in Node.

const PROMPT_LIFE = 120000; // the Rust side takes no answer after this (App::ask)
const PROMPT_SETTLE = 500;

/** `show(question)` and `close()` draw it; `now`, `later` and `cancel` are the clock. */
function promptQueue({ show, close, now = () => Date.now(), later = setTimeout, cancel = clearTimeout }) {
  const waiting = [];
  let current = null;

  function next() {
    while (!current && waiting.length) {
      const q = waiting.shift();
      if (q.until <= now()) {
        q.resolve(false);
        continue;
      }
      current = q;
      q.shownAt = now();
      if (q.until < Infinity) q.timer = later(() => finish(false), q.until - now());
      show(q.question);
    }
  }

  function finish(yes) {
    const q = current;
    if (!q) return;
    current = null;
    cancel(q.timer);
    close();
    q.resolve(yes);
    next();
  }

  return {
    /** Resolves with the answer; false when nobody answers within `life` milliseconds. */
    ask(question, life = Infinity) {
      return new Promise((resolve) => {
        waiting.push({ question, resolve, until: now() + life });
        next();
      });
    },
    /** A press of one of the two buttons. */
    answer(yes) {
      if (current && now() - current.shownAt >= PROMPT_SETTLE) finish(yes);
    },
    /** Escape, or the dialog went away: a no. */
    dismiss: () => finish(false),
  };
}

if (typeof module !== 'undefined' && module.exports) module.exports = { promptQueue, PROMPT_LIFE, PROMPT_SETTLE };
