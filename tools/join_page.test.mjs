// Tries the page a link leads to, docs/pages/join/index.html, against a small
// made-up document. Its links are those that `crates/link/tests/page.rs` holds the
// Rust side to.
//
//     node --test tools/join_page.test.mjs

import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import vm from 'node:vm';

const read = (path) => readFileSync(new URL(path, import.meta.url), 'utf8').replaceAll('\r\n', '\n');
const HTML = read('../docs/pages/join/index.html');
const EXAMPLES = JSON.parse(read('../crates/link/tests/fixtures/links.json'));
const SETUP = 'https://github.com/duck-oli/oli-launcher/releases/latest/download/oli-launcher-setup.exe';
const PC = 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/141.0 Safari/537.36';
// Where the page opens nothing by itself, so that each press can be tried alone.
const FIREFOX = 'Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:145.0) Gecko/20100101 Firefox/145.0';
const PHONES = [
  ['Mozilla/5.0 (iPhone; CPU iPhone OS 19_0 like Mac OS X) AppleWebKit/605.1.15 Mobile/15E148', 5],
  ['Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 Chrome/141.0 Mobile Safari/537.36', 5],
  // An iPad says it is a Mac.
  ['Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 Version/19.0 Safari/605.1.15', 5],
];
// The setup is of no use there either.
const OTHER_PCS = [
  ['Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 Version/19.0 Safari/605.1.15', 0],
  ['Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/141.0 Safari/537.36', 0],
  ['Mozilla/5.0 (X11; CrOS x86_64 14541.0.0) AppleWebKit/537.36 Chrome/141.0 Safari/537.36', 0],
];

const inside = (tag) => {
  const found = [...HTML.matchAll(new RegExp(`<${tag}>([\\s\\S]*?)</${tag}>`, 'g'))];
  assert.equal(found.length, 1, `one <${tag}>`);
  return found[0][1];
};
const SCRIPT = inside('script');
const STYLE = inside('style');
const MARKUP = HTML.replace(SCRIPT, '').replace(STYLE, '');

/** What a browser leaves of an address after its `#`. */
const hashOf = (letters) => new URL(EXAMPLES.page + letters).hash;

/** The page as it is opened with `hash`. */
function open(hash, { userAgent = FIREFOX, maxTouchPoints = 0, clipboard = 'takes' } = {}) {
  const elements = {};
  for (const [, before, id, after, text] of MARKUP.matchAll(/<\w+([^<>]*?) id="([^"]+)"([^<>]*)>([^<]*)/g)) {
    const attributes = before + after;
    elements[id] = {
      textContent: text,
      className: /class="([^"]*)"/.exec(attributes)?.[1] ?? '',
      hidden: /\shidden\b/.test(attributes),
      onclick: null,
      value: '',
      // Where a browser leaves a field whose whole text was chosen: at its end.
      scrollLeft: 999,
      focus: () => (page.focused = id),
      select: () => (page.selected = id),
      setSelectionRange: (from, to) => (page.range = [id, from, to]),
    };
  }
  const listeners = {};
  const timers = new Map();
  let now = 0;
  let next = 1;
  const page = {
    elements,
    hash,
    went: [],
    copied: [],
    logged: [],
    inFront: true,
    focused: null,
    selected: null,
    range: null,
  };
  const listen = (name, listener) => (listeners[name] ??= []).push(listener);
  const log = (...said) => page.logged.push(said);
  const document = {
    body: { className: '' },
    title: /<title>([^<]*)<\/title>/.exec(HTML)[1],
    getElementById: (id) => elements[id] ?? null,
    get visibilityState() {
      return page.inFront ? 'visible' : 'hidden';
    },
    hasFocus: () => page.inFront,
  };
  // Nothing else is there: a request, or a store, is a name that is not known.
  vm.runInNewContext(SCRIPT, {
    document,
    location: {
      get hash() {
        return page.hash;
      },
      set href(address) {
        page.went.push(address);
      },
    },
    navigator: {
      userAgent,
      maxTouchPoints,
      // None where the browser has no way to it.
      clipboard:
        clipboard === 'none'
          ? undefined
          : {
              writeText: (text) => {
                if (clipboard === 'refuses') return Promise.reject(new Error('NotAllowedError'));
                page.copied.push(text);
                return Promise.resolve();
              },
            },
    },
    console: { log, info: log, warn: log, error: log, debug: log },
    addEventListener: listen,
    setTimeout: (run, after) => {
      timers.set(next, { run, at: now + after });
      return next++;
    },
    clearTimeout: (id) => timers.delete(id),
  });
  page.fire = (name) => (listeners[name] ?? []).forEach((listener) => listener());
  page.wait = (time) => {
    now += time;
    for (const [id, timer] of [...timers]) {
      if (timer.at <= now) {
        timers.delete(id);
        timer.run();
      }
    }
  };
  page.click = (id) => {
    assert.ok(page.shows(id), `${id} is there to be pressed`);
    elements[id].onclick();
  };
  page.shows = (id) => !elements[id].hidden && !(['get', 'open'].includes(id) && elements.steps.hidden);
  // The field with the link, where it is shown.
  page.byHand = () => (elements.hand.hidden ? null : elements.link.value);
  page.first = () => !elements.first.hidden;
  page.blocked = () => !elements.blocked.hidden;
  page.says = () => ({
    title: elements.title.textContent,
    words: elements.words.textContent,
    steps: page.shows('steps'),
    copy: page.shows('copy'),
    blue: ['get', 'open', 'copy'].filter((id) => page.shows(id) && elements[id].className === 'main'),
  });
  page.body = document.body;
  page.written = () => [
    document.title,
    ...Object.values(elements).flatMap((one) => [one.textContent, one.className, one.value]),
  ];
  page.fire('DOMContentLoaded');
  return page;
}

/** All that a press set going has been done. */
const settled = () => new Promise((done) => setImmediate(done));

const GOOD = EXAMPLES.good[1];
const INVITED = '마인크래프트 서버에 초대받았습니다';
const COPY_HINT = '안 열리면 런처의 [+]에 링크를 넣으세요';
const ALLOW = '브라우저가 물으면 열기를 허용하세요';
const INSTALLED = '설치가 끝나면 [열기]를 누르세요';

test('only its own script and style are let in, by their hashes', () => {
  const hash = (text) => `'sha256-${createHash('sha256').update(text).digest('base64')}'`;
  const policy = /<meta http-equiv="Content-Security-Policy" content="([^"]*)">/.exec(HTML)?.[1];
  assert.equal(
    policy,
    `default-src 'none'; script-src ${hash(SCRIPT)}; style-src ${hash(STYLE)}; img-src data:; base-uri 'none'; form-action 'none'`,
  );
  // Before what it is to hold back.
  assert.ok(HTML.indexOf('Content-Security-Policy') < HTML.indexOf('<style>'));
  // The policy would not let these in, and the page would be broken without a sound.
  assert.doesNotMatch(MARKUP, /\s(style|on\w+)=/i);
});

test('nothing of it comes from outside, and nothing is kept', () => {
  assert.doesNotMatch(HTML, /<(img|iframe|object|embed|form|base|audio|video)\b|\ssrc(set)?=|@import|url\(/i);
  // The one link is empty, so that the browser asks the server for no icon.
  assert.deepEqual(HTML.match(/<link\b[^>]*>/g), ['<link rel="icon" href="data:,">']);
  assert.deepEqual(HTML.match(/https?:\/\/[^'"\s<>]+/g), [SETUP, EXAMPLES.page]);
  assert.match(SCRIPT.trimStart(), /^const SETUP = 'https:/);
  assert.doesNotMatch(SCRIPT, /fetch|XMLHttpRequest|WebSocket|sendBeacon|Image\(|import\(|Storage|indexedDB|cookie|caches|console|innerHTML|document\.write/);
  assert.match(HTML, /<meta name="referrer" content="no-referrer">/);
});

test('a link is opened by the address of the launcher, and by no other', () => {
  for (const letters of EXAMPLES.good) {
    const page = open(hashOf(letters));
    assert.deepEqual(page.says(), { title: INVITED, words: '', steps: true, copy: false, blue: ['get'] });
    assert.deepEqual(page.went, [], 'nothing before it is asked for');
    page.click('open');
    assert.deepEqual(page.went, [EXAMPLES.scheme + letters.trim().toLowerCase()]);
  }
});

test('a link that was pressed opens the launcher by itself', () => {
  for (const letters of EXAMPLES.good) {
    const page = open(hashOf(letters), { userAgent: PC });
    const address = EXAMPLES.scheme + letters.trim().toLowerCase();
    assert.deepEqual(page.went, [address]);
    assert.deepEqual(page.says(), { title: INVITED, words: ALLOW, steps: true, copy: false, blue: ['get'] });
    // Coming back to the page opens nothing again.
    for (const event of ['focus', 'visibilitychange']) page.fire(event);
    page.wait(60_000);
    assert.deepEqual(page.went, [address]);
  }
});

test('where no launcher came up by itself, the page says how to get one', () => {
  const page = open(hashOf(GOOD), { userAgent: PC });
  page.wait(2499);
  assert.equal(page.first(), false);
  page.wait(1);
  assert.equal(page.first(), true);
  assert.deepEqual(page.says(), { title: INVITED, words: COPY_HINT, steps: true, copy: true, blue: ['get'] });
  page.click('get');
  page.wait(2500);
  assert.equal(page.says().words, INSTALLED);
  page.click('open');
  assert.deepEqual(page.went, [EXAMPLES.scheme + GOOD, SETUP, EXAMPLES.scheme + GOOD]);
});

test('[받기] pressed at once is not talked over by the launcher that did not come', () => {
  const page = open(hashOf(GOOD), { userAgent: PC });
  page.click('get');
  page.wait(2500);
  assert.equal(page.says().words, INSTALLED);
  assert.equal(page.first(), false);
});

test('another link put into the same tab opens by itself too, and what is no link does not', () => {
  const page = open(hashOf(GOOD), { userAgent: PC });
  page.hash = hashOf(EXAMPLES.good[0]);
  page.fire('hashchange');
  page.hash = '#no';
  page.fire('hashchange');
  page.wait(2500);
  assert.deepEqual(page.went, [EXAMPLES.scheme + GOOD, EXAMPLES.scheme + EXAMPLES.good[0]]);
  assert.equal(page.says().title, '초대 링크가 아닙니다');
});

test('what is no link opens nothing and offers nothing', () => {
  // As a browser gives it, and as it was typed.
  const hashes = EXAMPLES.bad.flatMap((letters) => [hashOf(letters), `#${letters}`]);
  for (const hash of [...hashes, '', '#', `#${'a'.repeat(1 << 20)}`]) {
    for (const userAgent of [PC, FIREFOX, PHONES[0][0]]) {
      const page = open(hash, { userAgent });
      assert.deepEqual(
        page.says(),
        { title: '초대 링크가 아닙니다', words: '서버 주인에게 링크를 다시 받으세요', steps: false, copy: false, blue: [] },
        hash.slice(0, 120),
      );
      assert.deepEqual(page.went, []);
    }
  }
});

test('what stands after # is written nowhere but into the address of the launcher', async () => {
  // Only where the link cannot be copied is it shown, which is tried further down.
  const page = open(hashOf(GOOD));
  const nowhere = () => {
    for (const written of page.written()) assert.ok(!written.toLowerCase().includes(GOOD.slice(0, 16)), written);
    assert.deepEqual(page.logged, []);
  };
  nowhere();
  for (const id of ['get', 'open']) {
    page.click(id);
    nowhere();
  }
  page.wait(2500);
  page.click('copy');
  await settled();
  nowhere();
  assert.deepEqual(page.went, [SETUP, EXAMPLES.scheme + GOOD]);
});

test('[받기] leads to the setup file of the newest release, and then [열기] is the blue one', () => {
  const page = open(hashOf(GOOD));
  page.click('get');
  assert.deepEqual(page.went, [SETUP]);
  assert.deepEqual(page.says(), {
    title: INVITED,
    words: '설치가 끝나면 [열기]를 누르세요',
    steps: true,
    copy: false,
    blue: ['open'],
  });
  page.click('get');
  assert.deepEqual(page.went, [SETUP, SETUP]);
});

test('[받기] says what to press where Windows or the browser holds the setup back', () => {
  const page = open(hashOf(GOOD));
  assert.equal(page.blocked(), false);
  page.click('get');
  assert.equal(page.blocked(), true);
  assert.match(
    MARKUP,
    /id="blocked" hidden>브라우저가 막으면 \[유지\], Windows가 막으면 \[추가 정보\], \[실행\]을 누르세요</,
  );
  assert.ok(MARKUP.indexOf('id="blocked"') < MARKUP.indexOf('id="words"'), 'before what comes after the setup');
  page.click('open');
  assert.equal(page.blocked(), false);
});

test('[받기] copies the link too, for the launcher that comes up without it', async () => {
  const page = open(hashOf(GOOD));
  page.click('get');
  await settled();
  assert.deepEqual(page.copied, [EXAMPLES.page + GOOD]);
  for (const clipboard of ['refuses', 'none']) {
    const page = open(hashOf(GOOD), { clipboard });
    page.click('get');
    await settled();
    // Nothing is said of it: [열기] does without.
    assert.deepEqual(page.went, [SETUP], clipboard);
    assert.equal(page.byHand(), null, clipboard);
    assert.equal(page.says().words, INSTALLED, clipboard);
    assert.deepEqual(page.logged, []);
  }
});

test('the step that was done has the round mark of the draft, from then on', () => {
  const mark = (page) => [page.elements.one.textContent, page.elements.one.className];
  const page = open(hashOf(GOOD));
  assert.deepEqual(mark(page), ['1', 'no']);
  page.click('open');
  page.wait(2500);
  assert.deepEqual(mark(page), ['1', 'no'], 'opening is not getting');
  page.click('get');
  assert.deepEqual(mark(page), ['✓', 'no ok']);
  page.click('open');
  assert.deepEqual(mark(page), ['✓', 'no ok']);
  page.wait(2500);
  assert.deepEqual(mark(page), ['✓', 'no ok']);
  // The draft's: green on the grey round.
  assert.match(STYLE, /--run:#7fdb92/);
  assert.match(STYLE, /\.no\.ok\{color:var\(--run\)\}/);
});

test('[열기] that fails without [받기] before points to [받기]', () => {
  const page = open(hashOf(GOOD));
  page.click('open');
  assert.equal(page.first(), false);
  assert.deepEqual(page.says().blue, ['open']);
  page.wait(2500);
  assert.equal(page.first(), true);
  assert.deepEqual(page.says(), { title: INVITED, words: COPY_HINT, steps: true, copy: true, blue: ['get'] });
  assert.match(MARKUP, /id="first" hidden>런처가 없으면 먼저 설치하세요</);
  page.click('get');
  assert.equal(page.first(), false);
  assert.deepEqual(page.says().blue, ['open']);

  // Once it was fetched, a failure says nothing of fetching.
  page.click('open');
  page.wait(2500);
  assert.equal(page.first(), false);
  assert.deepEqual(page.says(), { title: INVITED, words: COPY_HINT, steps: true, copy: true, blue: ['open'] });
});

test('the link can be copied where the page is still in front 2.5 s after [열기]', async () => {
  const page = open(hashOf(GOOD.toUpperCase()));
  page.click('open');
  page.wait(2499);
  assert.equal(page.says().words, ALLOW);
  assert.equal(page.says().copy, false);
  page.wait(1);
  assert.deepEqual(page.says(), { title: INVITED, words: COPY_HINT, steps: true, copy: true, blue: ['get'] });
  page.click('copy');
  await settled();
  // The link as the manager writes it, which the [+] of the launcher takes.
  assert.deepEqual(page.copied, [EXAMPLES.page + GOOD]);
  assert.equal(page.elements.copy.textContent, '복사했습니다');
  page.wait(2000);
  assert.equal(page.elements.copy.textContent, '링크 복사');
});

test('where the launcher or a question of the browser took the front, nothing is said to have failed', () => {
  const page = open(hashOf(GOOD));
  page.click('open');
  page.inFront = false;
  page.wait(2500);
  assert.equal(page.says().words, ALLOW);
  assert.equal(page.says().copy, false);
});

test('back in front after [열기], however late, the page offers the link to copy', () => {
  const page = open(hashOf(GOOD));
  // Nothing was asked for yet.
  page.fire('focus');
  assert.equal(page.says().words, '');
  page.click('open');
  page.inFront = false;
  page.fire('visibilitychange');
  page.wait(1000);
  page.inFront = true;
  page.fire('focus');
  assert.equal(page.says().words, ALLOW, 'a launcher may still be starting');
  page.inFront = false;
  page.wait(60_000);
  assert.equal(page.says().words, ALLOW);
  for (const event of ['focus', 'visibilitychange']) {
    page.fire(event);
    assert.equal(page.says().words, ALLOW, `${event} while another has the front`);
  }
  page.inFront = true;
  page.fire('focus');
  assert.deepEqual(page.says(), { title: INVITED, words: COPY_HINT, steps: true, copy: true, blue: ['get'] });
});

test('coming back to the page says nothing once [받기] was pressed after', () => {
  const page = open(hashOf(GOOD));
  page.click('open');
  page.inFront = false;
  page.wait(2500);
  page.click('get');
  page.inFront = true;
  page.fire('focus');
  assert.equal(page.says().words, INSTALLED);
});

/** The page where [링크 복사] is offered: a phone, or a PC that took no launcher. */
const offering = (on, clipboard) => {
  if (on === 'phone') return open(hashOf(GOOD), { userAgent: PHONES[0][0], clipboard });
  const page = open(hashOf(GOOD), { clipboard });
  page.click('open');
  page.wait(2500);
  return page;
};

test('a link that cannot be copied stands in a field, chosen already', async () => {
  for (const clipboard of ['refuses', 'none']) {
    for (const on of ['phone', 'pc']) {
      const page = offering(on, clipboard);
      assert.equal(page.byHand(), null);
      page.click('copy');
      await settled();
      const said = `${on}, ${clipboard}`;
      assert.equal(page.byHand(), EXAMPLES.page + GOOD, said);
      assert.equal(page.focused, 'link', said);
      assert.equal(page.selected, 'link', said);
      assert.deepEqual(page.range, ['link', 0, page.byHand().length], said);
      assert.equal(page.elements.link.scrollLeft, 0, `${said}: read from its start`);
      // The button that could not do it is gone.
      assert.equal(page.says().copy, false, said);
      assert.deepEqual(page.logged, []);
    }
  }
  assert.match(MARKUP, /id="hand" hidden><span>링크를 복사하세요<\/span><input id="link" readonly/);
});

test('where the link is copied no field shows it', async () => {
  for (const on of ['phone', 'pc']) {
    const page = offering(on, 'takes');
    page.click('copy');
    await settled();
    assert.equal(page.byHand(), null, on);
    assert.equal(page.elements.link.value, '', on);
  }
});

test('the field and what it holds go with what the page shows next', async () => {
  const page = offering('pc', 'refuses');
  page.click('copy');
  await settled();
  page.click('open');
  assert.equal(page.byHand(), null);
  assert.equal(page.elements.link.value, '');

  page.wait(2500);
  page.click('copy');
  await settled();
  page.hash = '#no';
  page.fire('hashchange');
  assert.equal(page.byHand(), null);
  assert.equal(page.elements.link.value, '');
});

test('a refusal that comes after the page shows something else puts no field there', async () => {
  const page = offering('pc', 'refuses');
  page.click('copy');
  page.click('get');
  await settled();
  assert.equal(page.byHand(), null);
  assert.equal(page.says().words, INSTALLED);
});

test('only the last press is waited for', () => {
  const page = open(hashOf(GOOD));
  page.click('open');
  page.wait(2000);
  page.click('open');
  page.wait(500);
  assert.equal(page.says().words, ALLOW, 'the first press is forgotten');
  page.wait(2000);
  assert.equal(page.says().words, COPY_HINT);
  page.click('open');
  page.click('get');
  page.wait(2500);
  assert.equal(page.says().words, INSTALLED);
});

test('whatever is no Windows is told to open it on a PC with it, and can copy the link', async () => {
  for (const [userAgent, maxTouchPoints] of [...PHONES, ...OTHER_PCS]) {
    const page = open(hashOf(GOOD), { userAgent, maxTouchPoints });
    assert.deepEqual(page.says(), { title: 'Windows PC에서 열어 주세요', words: 'PC에서 이 링크를 다시 누르세요', steps: false, copy: true, blue: ['copy'] }, userAgent);
    assert.equal(page.body.className, 'narrow');
    page.click('copy');
    await settled();
    assert.deepEqual(page.copied, [EXAMPLES.page + GOOD]);
    assert.deepEqual(page.went, []);
  }
});

test('only a phone has the narrow page of the draft', () => {
  assert.match(STYLE, /\.narrow main,\.narrow footer\{max-width:360px;margin:0 auto\}/);
  for (const hash of [hashOf(GOOD), '#no']) assert.equal(open(hash).body.className, '');
  assert.equal(open('#no', { userAgent: PHONES[0][0] }).body.className, '');
});

test('another link put into the same tab is the one that is opened', () => {
  const page = open(hashOf(GOOD));
  page.click('open');
  page.hash = hashOf(EXAMPLES.good[0]);
  page.fire('hashchange');
  page.wait(2500);
  assert.equal(page.says().words, '');
  page.click('open');
  assert.deepEqual(page.went.at(-1), EXAMPLES.scheme + EXAMPLES.good[0]);
  page.hash = '#no';
  page.fire('hashchange');
  assert.equal(page.says().title, '초대 링크가 아닙니다');
});
