// Tests for the scrobbling plugin's logic, against fake Last.fm and
// ListenBrainz services. Run with: npm run test:plugins

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { test } from "node:test";
import { LASTFM_API, LISTENBRAINZ_API, Scrobbler, leftOut, sign } from "../../plugins/scrobbling/scrobbler.js";
import { createRuntime } from "../../src/plugin-runtime.js";

const KEY = { key: "app-key", secret: "app-secret" };
const md5 = (s) => createHash("md5").update(s, "utf8").digest("hex");

function track(id, extra = {}) {
  return { id, title: `Song ${id}`, artist: "Artist", albumArtist: "Artist", album: "Album", duration: 200, trackNo: id, ...extra };
}

const json = (status, body) => ({ status, ok: status >= 200 && status < 300, text: JSON.stringify(body), json: () => body });

/** A Scrobbler wired to fakes. `answer(call)` plays the services; calls are recorded. */
function setup({ answer, secrets = {}, settings = {}, builtInKey = KEY } = {}) {
  const calls = [];
  const timers = [];
  const sets = [];
  const store = { ...settings };
  const keychain = { ...secrets };
  const s = new Scrobbler({
    http: async (url, init = {}) => {
      const call = { url, method: init.method ?? "GET", headers: init.headers ?? {}, body: init.body };
      calls.push(call);
      return (answer ?? defaultAnswer)(call);
    },
    settings: {
      get: (k) => store[k],
      set: async (k, v) => {
        sets.push(k);
        store[k] = v;
      },
    },
    secrets: {
      get: async (k) => keychain[k] ?? null,
      set: async (k, v) => void (keychain[k] = v),
      delete: async (k) => void delete keychain[k],
    },
    builtInKey,
    version: "1.0.0",
    setTimeout: (fn, delay) => (timers.push({ fn, delay }), timers.length),
    clearTimeout: () => {},
    log: () => {},
  });
  return { s, calls, timers, sets, store, keychain };
}

function defaultAnswer(call) {
  if (call.url === LASTFM_API) return json(200, { scrobbles: {} });
  if (call.url.endsWith("/1/submit-listens")) return json(200, { status: "ok" });
  throw new Error(`unexpected ${call.url}`);
}

const BOTH = { lastfmSession: "sk-1", listenbrainzToken: "lb-token" };

/** What Last.fm answers when only a paid API account may call a method. */
const PRO_REQUIRED = { error: 33, message: "Pro Required - The owner of this API key must have an active Pro subscription to call this method" };
const isHeart = (method) => method === "track.love" || method === "track.unlove";

test("the signature follows Last.fm's rule", () => {
  const p = { method: "track.scrobble", api_key: "k", sk: "s", "artist[0]": "Björk", format: "json" };
  assert.equal(sign(p, "secret"), md5("api_keykartist[0]Björkmethodtrack.scrobbleskssecret"));
});

test("nothing is queued without an account", async () => {
  const { s, store } = setup();
  await s.listened(track(1), 1000);
  assert.equal(s.queue.length, 0);
  assert.equal(store.queue, undefined);
});

test("tracks without an artist or title are skipped", async () => {
  const { s } = setup({ secrets: BOTH });
  await s.listened(track(1, { artist: "", albumArtist: "" }), 1000);
  await s.listened(track(2, { title: "" }), 1000);
  assert.equal(s.queue.length, 0);
  // The album artist stands in for a missing artist.
  await s.listened(track(3, { artist: "", albumArtist: "Band" }), 1000);
  assert.equal(s.queue[0].artist, "Band");
});

test("a listen goes to both services, signed, with every detail", async () => {
  const { s, calls, store } = setup({ secrets: BOTH });
  await s.listened(track(1, { albumArtist: "Various" }), 1700000000);
  assert.equal(JSON.parse(store.queue).length, 1, "saved before sending");
  await s.flush();

  const fm = calls.find((c) => c.url === LASTFM_API);
  assert.equal(fm.method, "POST");
  assert.deepEqual(
    { ...fm.body, api_sig: undefined },
    {
      "artist[0]": "Artist",
      "track[0]": "Song 1",
      "timestamp[0]": "1700000000",
      "album[0]": "Album",
      "albumArtist[0]": "Various",
      "duration[0]": "200",
      "trackNumber[0]": "1",
      method: "track.scrobble",
      api_key: "app-key",
      sk: "sk-1",
      format: "json",
      api_sig: undefined,
    },
  );
  const { api_sig, ...unsigned } = fm.body;
  assert.equal(api_sig, sign(unsigned, "app-secret"));

  const lb = calls.find((c) => c.url === `${LISTENBRAINZ_API}/1/submit-listens`);
  assert.equal(lb.headers.Authorization, "Token lb-token");
  assert.deepEqual(JSON.parse(lb.body), {
    listen_type: "single",
    payload: [
      {
        listened_at: 1700000000,
        track_metadata: {
          artist_name: "Artist",
          track_name: "Song 1",
          release_name: "Album",
          additional_info: { submission_client: "Honeycomb", media_player: "Honeycomb", submission_client_version: "1.0.0", duration_ms: 200000, tracknumber: 1 },
        },
      },
    ],
  });
  assert.equal(s.queue.length, 0);
  assert.equal(store.queue, "[]");
  assert.equal(s.error, null);
});

test("offline listens wait, retry with backoff, and go out in order", async () => {
  let online = false;
  const { s, calls, timers } = setup({
    secrets: { lastfmSession: "sk" },
    answer: (c) => {
      if (!online) throw new Error("network down");
      return defaultAnswer(c);
    },
  });
  await s.listened(track(2), 2000);
  await s.listened(track(1), 1000);
  await s.flush();
  assert.match(s.error, /Couldn't reach Last\.fm: network down/);
  assert.equal(s.queue.length, 2);
  assert.equal(timers.at(-1).delay, 30_000);
  await s.flush();
  assert.equal(timers.at(-1).delay, 60_000);
  for (let i = 0; i < 10; i++) await s.flush();
  assert.equal(timers.at(-1).delay, 15 * 60_000, "capped at 15 minutes");

  online = true;
  calls.length = 0;
  await s.flush();
  assert.equal(s.error, null);
  assert.equal(s.queue.length, 0);
  assert.equal(calls.length, 1, "both in one request");
  assert.equal(calls[0].body["timestamp[0]"], "1000", "oldest first");
  assert.equal(calls[0].body["timestamp[1]"], "2000");
});

test("big backlogs go in batches of 50 (Last.fm) and 100 (ListenBrainz)", async () => {
  const { s, calls } = setup({ secrets: BOTH });
  s.flushSoon = () => {};
  for (let i = 1; i <= 120; i++) await s.listened(track(i), i);
  await s.flush();
  const fm = calls.filter((c) => c.url === LASTFM_API).map((c) => Object.keys(c.body).filter((k) => k.startsWith("artist[")).length);
  const lb = calls.filter((c) => c.url.endsWith("/submit-listens")).map((c) => JSON.parse(c.body).payload.length);
  assert.deepEqual(fm, [50, 50, 20]);
  assert.deepEqual(lb, [100, 20]);
  assert.equal(JSON.parse(calls.find((c) => c.url.endsWith("/submit-listens")).body).listen_type, "import");
  assert.equal(s.queue.length, 0);
});

test("a dead Last.fm session signs out of Last.fm only", async () => {
  const { s, calls, keychain, store } = setup({
    secrets: BOTH,
    settings: { lastfmUser: "me" },
    answer: (c) => (c.url === LASTFM_API ? json(403, { error: 9, message: "Invalid session key" }) : defaultAnswer(c)),
  });
  await s.listened(track(1), 1000);
  await s.flush();
  assert.match(s.error, /Invalid session key \(error 9\)\. Sign in again/);
  assert.equal(keychain.lastfmSession, undefined);
  assert.equal(store.lastfmUser, "");
  assert.ok(calls.some((c) => c.url.endsWith("/submit-listens")) || s.queue.every((e) => !e.todo.includes("lastfm")));
  // ListenBrainz still gets it on the next pass.
  await s.flush();
  assert.equal(s.queue.length, 0);
  assert.equal((await s.status()).lastfmUser, null);
});

test("scrobbles a service refuses for good are skipped, not retried", async () => {
  const { s, timers } = setup({
    secrets: { listenbrainzToken: "t" },
    answer: () => json(400, { error: "bad listen" }),
  });
  await s.listened(track(1), 1000);
  const before = timers.length;
  await s.flush();
  assert.equal(s.queue.length, 0);
  assert.equal(s.error, null);
  assert.equal(timers.length, before, "no retry scheduled");
});

test("a rate limit is retried later", async () => {
  const { s } = setup({ secrets: { lastfmSession: "sk" }, answer: () => json(200, { error: 29, message: "Rate limit exceeded" }) });
  await s.listened(track(1), 1000);
  await s.flush();
  assert.equal(s.queue.length, 1);
  assert.match(s.error, /Rate limit/);
});

test("the queue survives a restart", async () => {
  const first = setup({ secrets: BOTH, answer: () => { throw new Error("offline"); } });
  await first.s.listened(track(1), 1000);
  await first.s.listened(track(2), 2000);
  const second = setup({ secrets: BOTH, settings: { queue: first.store.queue } });
  assert.equal(second.s.queue.length, 2);
  await second.s.listened(track(3), 3000);
  assert.equal(new Set(second.s.queue.map((e) => e.id)).size, 3, "ids stay unique");
  await second.s.flush();
  assert.equal(second.s.queue.length, 0);
  // A broken saved queue doesn't stop the plugin.
  assert.equal(setup({ settings: { queue: "{nope" } }).s.queue.length, 0);
});

test("now playing goes to both services", async () => {
  const { s, calls } = setup({ secrets: BOTH });
  await s.nowPlaying(track(1));
  assert.equal(calls[0].body.method, "track.updateNowPlaying");
  assert.equal(calls[0].body.artist, "Artist");
  assert.equal(JSON.parse(calls[1].body).listen_type, "playing_now");
  // Failures are only logged.
  const down = setup({ secrets: BOTH, answer: () => { throw new Error("offline"); } });
  await down.s.nowPlaying(track(1));
  assert.equal(down.s.error, null);
});

test("signing in to Last.fm", async () => {
  let approved = false;
  const { s, keychain, store, calls } = setup({
    answer: (c) => {
      if (c.body.method === "auth.getToken") return json(200, { token: "tok" });
      if (c.body.method === "auth.getSession") {
        return approved ? json(200, { session: { key: "new-sk", name: "listener" } }) : json(403, { error: 14, message: "Unauthorized Token" });
      }
    },
  });
  const { token, url } = await s.lastfmBegin();
  assert.equal(token, "tok");
  assert.equal(url, "https://www.last.fm/api/auth/?api_key=app-key&token=tok");
  assert.equal(calls[0].body.sk, undefined);
  assert.equal(await s.lastfmFinish(token), null, "not approved yet");
  approved = true;
  assert.equal(await s.lastfmFinish(token), "listener");
  assert.equal(keychain.lastfmSession, "new-sk");
  assert.equal(store.lastfmUser, "listener");
  assert.equal((await s.status()).lastfmUser, "listener");
});

test("connecting ListenBrainz checks the token first", async () => {
  const { s, keychain, calls } = setup({
    answer: (c) => json(200, c.headers.Authorization === "Token good" ? { valid: true, user_name: "lb-user" } : { valid: false }),
  });
  await assert.rejects(s.listenbrainzConnect("bad"), /didn't accept that token/);
  assert.equal(keychain.listenbrainzToken, undefined);
  assert.equal(await s.listenbrainzConnect("  good \n"), "lb-user");
  assert.equal(keychain.listenbrainzToken, "good");
  assert.equal(calls[0].url, `${LISTENBRAINZ_API}/1/validate-token`);
});

test("signing out drops what was waiting for that service", async () => {
  const { s } = setup({ secrets: BOTH, answer: () => { throw new Error("offline"); } });
  await s.listened(track(1), 1000);
  await s.disconnect("lastfm");
  assert.deepEqual(s.queue[0].todo, ["listenbrainz"]);
  await s.disconnect("listenbrainz");
  assert.equal(s.queue.length, 0);
});

test("without a built-in key, the user's own key is used", async () => {
  const { s, calls } = setup({ builtInKey: null, secrets: { lastfmSession: "sk" } });
  assert.equal((await s.status()).lastfmKey, null);
  await assert.rejects(s.lastfmBegin(), /No Last\.fm API key/);
  await s.setOwnKey(" my-key ", "my-secret");
  assert.equal((await s.status()).lastfmKey, "own");
  await s.listened(track(1), 1000);
  await s.flush();
  const { api_sig, ...unsigned } = calls[0].body;
  assert.equal(unsigned.api_key, "my-key");
  assert.equal(api_sig, sign(unsigned, "my-secret"));
  await s.forgetOwnKey();
  assert.equal((await s.status()).lastfmKey, null);
  assert.equal((await s.status()).lastfmUser, null);
});

test("the built-in key wins over a pasted one", async () => {
  const { s } = setup({ secrets: { lastfmKey: "mine", lastfmSecret: "x" } });
  assert.deepEqual(await s.apiKey(), KEY);
  assert.equal((await s.status()).lastfmKey, "built-in");
});

test("the default timers work the way browsers call them", async () => {
  // WebKit throws when setTimeout is called with `this` set to anything but
  // the window, as happens if it's kept as a method on another object.
  const real = { set: globalThis.setTimeout, clear: globalThis.clearTimeout };
  globalThis.setTimeout = function (fn, ms) {
    if (this !== undefined && this !== globalThis) throw new TypeError("Can only call Window.setTimeout on instances of Window");
    return real.set(fn, ms);
  };
  globalThis.clearTimeout = function (id) {
    if (this !== undefined && this !== globalThis) throw new TypeError("Can only call Window.clearTimeout on instances of Window");
    return real.clear(id);
  };
  try {
    const s = new Scrobbler({
      http: async () => json(200, {}),
      settings: { get: () => undefined, set: async () => {} },
      secrets: { get: async () => null, set: async () => {}, delete: async () => {} },
      log: () => {},
    });
    s.flushSoon(0);
    s.flushSoon(5);
    s.stop();
  } finally {
    globalThis.setTimeout = real.set;
    globalThis.clearTimeout = real.clear;
  }
});

test("loves go to Last.fm on their own, and only the newest change per song waits", async () => {
  const { s, calls, store } = setup({ secrets: BOTH });
  s.flushSoon = () => {};
  await s.listened(track(1), 1000);
  await s.love(track(1), true);
  await s.love(track(1), false);
  assert.equal(JSON.parse(store.queue).filter((e) => e.kind === "love").length, 1);
  assert.equal((await s.status()).pending, 1);
  await s.flush();
  const methods = calls.filter((c) => c.url === LASTFM_API).map((c) => c.body.method);
  assert.deepEqual(methods, ["track.unlove", "track.scrobble"]);
  const scrobble = calls.find((c) => c.body?.method === "track.scrobble");
  assert.equal(scrobble.body["track[1]"], undefined);
  assert.equal(calls.filter((c) => c.url.endsWith("/1/submit-listens")).length, 1);
  assert.equal(store.queue, "[]");
});

test("loves wait without a Last.fm session, and a refused love is skipped", async () => {
  const none = setup({ secrets: { listenbrainzToken: "lb-token" } });
  await none.s.love(track(1), true);
  assert.equal(none.s.queue.length, 0);

  const { s, store } = setup({ secrets: BOTH, answer: () => json(200, { error: 6, message: "Track not found" }) });
  s.flushSoon = () => {};
  await s.love(track(2), true);
  await s.flush();
  assert.equal(store.queue, "[]");
});

test("loved songs are read from Last.fm page by page", async () => {
  const page = (n, total) =>
    json(200, { lovedtracks: { "@attr": { totalPages: String(total) }, track: [{ name: `Song ${n}`, artist: { name: "Artist" } }] } });
  const { s, calls } = setup({
    secrets: BOTH,
    settings: { lastfmUser: "me" },
    answer: (c) => page(Number(c.body.page), 2),
  });
  const loved = await s.lovedOnLastfm();
  assert.deepEqual(loved, [
    { title: "Song 1", artists: ["Artist"] },
    { title: "Song 2", artists: ["Artist"] },
  ]);
  assert.deepEqual(calls.map((c) => c.body.user), ["me", "me"]);
});

for (const loved of [true, false]) {
  test(`${loved ? "a heart" : "an unheart"} Last.fm wants a paid account for is reported, and plays still go out`, async () => {
    const { s, calls, timers, store } = setup({
      secrets: BOTH,
      answer: (c) => (isHeart(c.body.method) ? json(403, PRO_REQUIRED) : defaultAnswer(c)),
    });
    s.flushSoon = () => {};
    assert.equal((await s.status()).lovesRefused, false, "not assumed before Last.fm says so");
    await s.love(track(1), loved);
    await s.listened(track(2), 1000);
    await s.flush();
    assert.equal((await s.status()).lovesRefused, true);
    assert.deepEqual(
      calls.map((c) => (c.url === LASTFM_API ? c.body.method : JSON.parse(c.body).listen_type)),
      [loved ? "track.love" : "track.unlove", "track.scrobble", "single"],
    );
    assert.equal(store.queue, "[]");
    assert.equal(s.error, null);
    assert.equal(timers.length, 0, "no retry scheduled");
  });
}

test("the report about hearts outlasts a restart, and only a heart that gets through clears it", async () => {
  let answer = () => json(200, PRO_REQUIRED);
  const first = setup({ secrets: BOTH, answer: () => answer() });
  first.s.flushSoon = () => {};
  await first.s.love(track(1), true);
  await first.s.flush();

  const { s, sets, store } = setup({ secrets: BOTH, settings: first.store, answer: () => answer() });
  s.flushSoon = () => {};
  const refused = async () => (await s.status()).lovesRefused;
  assert.equal(await refused(), true);
  answer = () => json(200, { error: 6, message: "Track not found" });
  await s.love(track(2), true);
  await s.flush();
  assert.equal(await refused(), true, "a song Last.fm doesn't know says nothing about hearts");
  await s.listened(track(3), 1000);
  answer = () => json(200, {});
  await s.flush();
  assert.equal(await refused(), true, "neither does a play");

  await s.love(track(4), true);
  await s.flush();
  assert.equal(await refused(), false);
  assert.equal(store.lovesRefused, "0");
  await s.love(track(5), true);
  await s.flush();
  assert.equal(sets.filter((k) => k === "lovesRefused").length, 1, "saved only when it changes");
});

test("hearts refused for other reasons aren't reported, and a new API key starts clean", async () => {
  const { s } = setup({ secrets: BOTH, answer: () => json(200, { error: 6, message: "Track not found" }) });
  s.flushSoon = () => {};
  await s.love(track(1), true);
  await s.flush();
  assert.equal((await s.status()).lovesRefused, false);

  const own = setup({ builtInKey: null, settings: { lovesRefused: "1" } });
  await own.s.setOwnKey("my-key", "my-secret");
  assert.equal((await own.s.status()).lovesRefused, false);
});

test("importing loved songs explains when Last.fm wants a paid account", async () => {
  let error = PRO_REQUIRED;
  const { s } = setup({ secrets: BOTH, settings: { lastfmUser: "me" }, answer: () => json(403, error) });
  await assert.rejects(s.lovedOnLastfm(), (e) => /paid account/.test(e.message) && !/error 33|Pro Required/.test(e.message));
  assert.equal((await s.status()).lovesRefused, false, "says nothing about sending hearts");
  error = { error: 6, message: "User not found" };
  await assert.rejects(s.lovedOnLastfm(), /Last\.fm: User not found \(error 6\)/);
});

test("Settings says below the Last.fm row that hearts are refused, until one gets through", async (t) => {
  const { port1: host, port2 } = new MessageChannel();
  t.after(() => (host.close(), port2.close()));
  const secrets = { lastfmSession: "sk", lastfmKey: "key", lastfmSecret: "secret" };
  let paid = false;
  const answers = {
    "secrets.get": (key) => secrets[key] ?? null,
    "http.request": ({ body }) => {
      const free = !isHeart(new URLSearchParams(body).get("method")) && !body.includes("getLovedTracks");
      return { status: 200, headers: {}, body: JSON.stringify(free || paid ? {} : PRO_REQUIRED) };
    },
  };
  const kids = new Map();
  const toasts = [];
  let root;
  host.onmessage = ({ data }) => {
    if (data.call) host.postMessage({ reply: data.id, ok: true, value: answers[data.call]?.(...data.args) });
    for (const [kind, a, b] of data.ops ?? []) {
      if (kind === "root") root = a;
      else if (kind === "set") kids.set(a, b);
      else if (kind === "add") kids.set(a, [...(kids.get(a) ?? []), ...b]);
      else if (kind === "toast") toasts.push([a, b]);
    }
  };
  const texts = (id = root) => (kids.get(id) ?? []).flatMap((k) => (typeof k === "string" ? [k] : texts(k)));
  const until = async (done) => {
    for (let i = 0; i < 400 && !done(); i++) await new Promise((r) => setTimeout(r, 5));
    assert.ok(done(), texts().join(" | "));
  };
  const note = () => texts().findIndex((s) => /only takes hearts from apps with a paid account/.test(s));
  const promised = () => texts().some((s) => /Loving a song in Honeycomb loves it on Last\.fm too/.test(s));

  const manifest = { id: "scrobbling", name: "Scrobbling", version: "1.0.0", main: "main.js" };
  await createRuntime(port2, { manifest, settings: { lastfmUser: "me" }, main: "main.js" }, () => import("../../plugins/scrobbling/main.js")).start();
  host.postMessage({ event: "section", index: 0, key: "s1" });
  await until(() => texts().includes("Last.fm: signed in as me"));
  assert.deepEqual([note(), promised()], [-1, true]);

  host.postMessage({ event: "loved", track: track(1), loved: true });
  await until(() => note() >= 0);
  assert.equal(note(), texts().indexOf("ListenBrainz") - 1, "right below the Last.fm row");
  assert.equal(promised(), false, "the text below doesn't promise the opposite");

  // The newest one: each redraw makes new buttons and drops the old ones.
  const [importButton] = [...kids].findLast(([, k]) => k[0] === "Import loved songs");
  host.postMessage({ event: "dom", id: importButton, type: "click" });
  await until(() => toasts.length);
  assert.match(toasts[0][0], /^Last\.fm only shares loved songs with apps that have a paid account/);
  assert.equal(toasts[0][1], true);

  paid = true;
  host.postMessage({ event: "loved", track: track(2), loved: true });
  await until(() => note() < 0);
  assert.equal(promised(), true);
  host.postMessage({ event: "deactivate" });
});

test("default settings scrobble everything as before", async () => {
  const { s, calls } = setup({ secrets: BOTH });
  const book = track(1, { genre: "Audiobook", path: "C:/Music/Audiobooks/book.m4b" });
  assert.equal(leftOut(book, s.rules()), false);
  await s.nowPlaying(book);
  assert.equal(calls.length, 2);
  await s.listened(book, 1000);
  assert.equal(s.queue.length, 1);
  await s.flush();
  assert.equal(s.queue.length, 0);
  assert.equal(calls.length, 4);
});

test("audiobooks and podcasts are left out only with the switch on", () => {
  for (const genre of ["Audiobook", "Audiobooks", "Audio Book", "Podcast", "Podcasts", "Spoken Word", "Comedy; Podcast", "Fiction / Audio Book"]) {
    const t = track(1, { genre, path: "/music/ep1.mp3" });
    assert.equal(leftOut(t, { spoken: false }), false, `${genre} off`);
    assert.equal(leftOut(t, { spoken: true }), true, `${genre} on`);
  }
  const m4b = track(2, { genre: "Rock", path: "C:\\Books\\Dune.M4B" });
  assert.equal(leftOut(m4b, { spoken: false }), false);
  assert.equal(leftOut(m4b, { spoken: true }), true);

  assert.equal(leftOut(track(3, { genre: "Rock", path: "/music/song.mp3" }), { spoken: true }), false);
  assert.equal(leftOut(track(4, { genre: "", path: "/music/not-really.m4b.mp3" }), { spoken: true }), false);
});

test("picked genres match inside multi-genre tags case-insensitively", () => {
  const rules = { genres: ["audiobook", "Soundtrack"] };
  assert.equal(leftOut(track(1, { genre: "Rock; Audiobook" }), rules), true);
  assert.equal(leftOut(track(2, { genre: "Jazz, SOUNDTRACK / Score" }), rules), true);
  assert.equal(leftOut(track(3, { genre: "Rock / Pop" }), rules), false);
  assert.equal(leftOut(track(4, { genre: "Soundtracks" }), rules), false);
  assert.equal(leftOut(track(5, { genre: "" }), rules), false);
});

test("folder matching treats slashes the same and respects folder boundaries", () => {
  const rules = { folders: ["C:/Music/Audio", "/Users/Me/Podcasts/"] };
  assert.equal(leftOut(track(1, { path: "C:\\Music\\Audio\\x.mp3" }), rules), true);
  assert.equal(leftOut(track(2, { path: "c:/music/audio/sub/x.mp3" }), rules), true);
  assert.equal(leftOut(track(3, { path: "C:/Music/Audiobooks/x.mp3" }), rules), false);
  assert.equal(leftOut(track(4, { path: "/users/me/podcasts/ep1.mp3" }), rules), true);
  assert.equal(leftOut(track(5, { path: "/Users/Me/Podcasts2/ep1.mp3" }), rules), false);
  assert.equal(leftOut(track(6), rules), false);
  // Trailing slash on the saved folder makes no difference.
  assert.equal(leftOut(track(7, { path: "C:/Music/Audio/x.mp3" }), { folders: ["C:\\Music\\Audio\\"] }), true);
  assert.equal(leftOut(track(8, { path: "C:/Music/Audiobooks/x.mp3" }), { folders: ["C:\\Music\\Audio\\"] }), false);
  // Root folders match everything inside them and nothing on another drive.
  assert.equal(leftOut(track(9, { path: "C:\\song.mp3" }), { folders: ["C:/"] }), true);
  assert.equal(leftOut(track(10, { path: "D:\\song.mp3" }), { folders: ["C:/"] }), false);
  assert.equal(leftOut(track(11, { path: "/music/song.mp3" }), { folders: ["/"] }), true);
});

test("a left-out song sends no now playing and queues no scrobble for either service", async () => {
  const { s, calls, store } = setup({
    secrets: BOTH,
    settings: {
      skipSpoken: "1",
      skipGenres: JSON.stringify(["Soundtrack"]),
      skipFolders: JSON.stringify(["C:/Music/Sleep"]),
    },
  });
  const skipped = [
    track(1, { path: "/books/chapter1.m4b" }),
    track(2, { genre: "Score; Soundtrack" }),
    track(3, { path: "C:\\Music\\Sleep\\rain.flac" }),
  ];
  for (const t of skipped) {
    await s.nowPlaying(t);
    await s.listened(t, 1000);
  }
  assert.equal(calls.length, 0);
  assert.equal(s.queue.length, 0);
  assert.equal(store.queue, undefined);

  // A song outside those rules still reaches both services.
  const kept = track(4, { genre: "Rock", path: "C:/Music/Sleepy/song.flac" });
  await s.nowPlaying(kept);
  await s.listened(kept, 2000);
  await s.flush();
  assert.deepEqual(
    calls.map((c) => (c.url === LASTFM_API ? c.body.method : JSON.parse(c.body).listen_type)),
    ["track.updateNowPlaying", "playing_now", "track.scrobble", "single"],
  );
});

test("loves for a left-out song still go out", async () => {
  const { s, calls } = setup({ secrets: BOTH, settings: { skipSpoken: "1" } });
  s.flushSoon = () => {};
  const book = track(1, { genre: "Audiobook", path: "/books/dune.m4b" });
  await s.listened(book, 1000);
  assert.equal(s.queue.length, 0);
  await s.love(book, true);
  await s.flush();
  await s.love(book, false);
  await s.flush();
  assert.deepEqual(
    calls.map((c) => c.body.method),
    ["track.love", "track.unlove"],
  );
});

test("changing exclusion settings applies to the next song without a new Scrobbler", async () => {
  const { s, store } = setup({ secrets: BOTH });
  s.flushSoon = () => {};
  const holiday = track(1, { genre: "Christmas; Pop", path: "C:/Music/Holiday/song.mp3" });

  await s.listened(holiday, 1000);
  assert.equal(s.queue.length, 1);

  assert.equal(await s.addSkipGenre("   "), false);
  assert.equal(await s.addSkipGenre("Christmas"), true);
  assert.equal(await s.addSkipGenre("christmas"), false, "duplicate ignored");
  await s.listened(holiday, 2000);
  assert.equal(s.queue.length, 1);

  await s.removeSkipGenre("Christmas");
  await s.listened(holiday, 3000);
  assert.equal(s.queue.length, 2);

  assert.equal(await s.addSkipFolder('  "C:\\Music\\Holiday\\"  '), true);
  assert.equal(await s.addSkipFolder("C:/music/holiday"), false, "duplicate ignored");
  assert.deepEqual(JSON.parse(store.skipFolders), ["C:\\Music\\Holiday\\"]);
  await s.listened(holiday, 4000);
  assert.equal(s.queue.length, 2);

  await s.removeSkipFolder("C:\\Music\\Holiday\\");
  store.skipSpoken = "1";
  await s.listened(track(2, { genre: "Podcast" }), 5000);
  assert.equal(s.queue.length, 2);
  store.skipSpoken = "0";
  await s.listened(track(2, { genre: "Podcast" }), 6000);
  assert.equal(s.queue.length, 3);

  store.skipGenres = "{nope";
  store.skipFolders = "123";
  await s.listened(holiday, 7000);
  assert.equal(s.queue.length, 4);
});

test("a batch of device plays queues once, saves once, and sends in one call per service", async () => {
  const { s, calls, timers, sets, store } = setup({ secrets: BOTH });
  let changes = 0;
  s.onChange(() => changes++);

  await s.listenedMany([
    { track: track(1), playedAt: 1700000100 },
    { track: track(2), playedAt: 1700000400 },
    { track: track(3), playedAt: 1700000700 },
  ]);

  assert.equal(s.queue.length, 3);
  assert.deepEqual(
    s.queue.map((e) => [e.title, e.playedAt, e.todo]),
    [
      ["Song 1", 1700000100, ["lastfm", "listenbrainz"]],
      ["Song 2", 1700000400, ["lastfm", "listenbrainz"]],
      ["Song 3", 1700000700, ["lastfm", "listenbrainz"]],
    ],
  );
  assert.equal(sets.filter((k) => k === "queue").length, 1, "queue saved once per batch");
  assert.equal(changes, 1, "changed() called once");
  assert.equal(timers.length, 1, "flushSoon called once");
  assert.equal(timers[0].delay, 0);
  assert.equal(calls.length, 0, "no now playing sent");

  await s.flush();

  const fm = calls.filter((c) => c.url === LASTFM_API);
  const lb = calls.filter((c) => c.url === `${LISTENBRAINZ_API}/1/submit-listens`);
  assert.equal(fm.length, 1);
  assert.equal(lb.length, 1);
  assert.equal(calls.length, 2);
  assert.equal(fm[0].body.method, "track.scrobble");
  assert.deepEqual(
    [0, 1, 2].map((i) => [fm[0].body[`track[${i}]`], fm[0].body[`timestamp[${i}]`]]),
    [
      ["Song 1", "1700000100"],
      ["Song 2", "1700000400"],
      ["Song 3", "1700000700"],
    ],
  );
  const lbBody = JSON.parse(lb[0].body);
  assert.equal(lbBody.listen_type, "import");
  assert.deepEqual(
    lbBody.payload.map((p) => [p.track_metadata.track_name, p.listened_at]),
    [
      ["Song 1", 1700000100],
      ["Song 2", 1700000400],
      ["Song 3", 1700000700],
    ],
  );
  assert.equal(s.queue.length, 0);
  assert.equal(store.queue, "[]");
});

test("device plays skip left-out and unnamable songs, and queue nothing without an account", async () => {
  const none = setup();
  await none.s.listenedMany([
    { track: track(1), playedAt: 1000 },
    { track: track(2), playedAt: 2000 },
  ]);
  assert.equal(none.s.queue.length, 0);
  assert.equal(none.store.queue, undefined);
  assert.equal(none.sets.length, 0);
  assert.equal(none.timers.length, 0);

  const { s, sets, store, timers } = setup({
    secrets: BOTH,
    settings: {
      skipSpoken: "1",
      skipGenres: JSON.stringify(["Soundtrack"]),
      skipFolders: JSON.stringify(["C:/Music/Sleep"]),
    },
  });
  await s.listenedMany([
    { track: track(1, { path: "/books/ch1.m4b" }), playedAt: 1000 },
    { track: track(2, { genre: "Soundtrack" }), playedAt: 2000 },
  ]);
  assert.equal(s.queue.length, 0);
  assert.equal(store.queue, undefined);
  assert.equal(sets.length, 0);
  assert.equal(timers.length, 0);

  await s.listenedMany([
    { track: track(1, { path: "/books/ch1.m4b" }), playedAt: 1000 },
    { track: track(2, { genre: "Rock" }), playedAt: 2000 },
    { track: track(3, { path: "C:\\Music\\Sleep\\rain.flac" }), playedAt: 3000 },
    { track: track(4, { artist: "", albumArtist: "" }), playedAt: 4000 },
    { track: track(5, { genre: "Jazz" }), playedAt: 5000 },
  ]);
  assert.deepEqual(
    s.queue.map((e) => [e.title, e.playedAt]),
    [
      ["Song 2", 2000],
      ["Song 5", 5000],
    ],
  );
  assert.equal(sets.filter((k) => k === "queue").length, 1);
});

test("old device plays ignored by Last.fm are cleared after one send and reach ListenBrainz with their timestamps", async () => {
  const oldAt = 1700000000 - 30 * 86400;
  const recentAt = 1700000000;
  const { s, calls, timers, store } = setup({
    secrets: BOTH,
    answer: (c) => {
      if (c.url === LASTFM_API) {
        return json(200, {
          scrobbles: {
            "@attr": { accepted: 1, ignored: 1 },
            scrobble: [
              { ignoredMessage: { code: "3", "#text": "Timestamp was too old" } },
              { ignoredMessage: { code: "0", "#text": "" } },
            ],
          },
        });
      }
      return defaultAnswer(c);
    },
  });

  await s.listenedMany([
    { track: track(1), playedAt: oldAt },
    { track: track(2), playedAt: recentAt },
  ]);
  const timersBefore = timers.length;
  await s.flush();

  assert.equal(s.queue.length, 0);
  assert.equal(store.queue, "[]");
  assert.equal(s.error, null);
  assert.equal(timers.length, timersBefore, "no retry scheduled");

  const fm = calls.filter((c) => c.url === LASTFM_API);
  const lb = calls.filter((c) => c.url === `${LISTENBRAINZ_API}/1/submit-listens`);
  assert.equal(fm.length, 1);
  assert.equal(lb.length, 1);
  assert.deepEqual(
    JSON.parse(lb[0].body).payload.map((p) => p.listened_at),
    [oldAt, recentAt],
  );

  // Flushing again sends nothing.
  await s.flush();
  assert.equal(calls.length, 2);
});
