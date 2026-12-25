// Scrobbling plugin: wires the scrobbler to Honeycomb and draws its section
// in Settings → Plugins.

import { Scrobbler } from "./scrobbler.js";

/** @typedef {import("../../src/plugin-api").PluginContext} PluginContext */

/** @type {Scrobbler | null} */
let scrobbler = null;

/**
 * Release builds carry the app's Last.fm API key in `lastfm-key.js`, written by
 * CI from its secrets (see .github/workflows/build.yml). It's never in the repo;
 * without it, users can paste their own key.
 */
async function builtInKey() {
  try {
    const m = await import("./lastfm-key.js");
    return m.default?.key && m.default?.secret ? m.default : null;
  } catch {
    return null;
  }
}

/** @param {PluginContext} ctx */
export async function activate(ctx) {
  scrobbler = new Scrobbler({
    http: ctx.http.request,
    settings: ctx.settings,
    secrets: ctx.secrets,
    builtInKey: await builtInKey(),
    version: ctx.manifest.version,
  });
  const s = scrobbler;
  ctx.player.onNowPlaying((t) => void s.nowPlaying(t));
  ctx.player.onListened((t, playedAt) => void s.listened(t, playedAt));
  ctx.player.onDevicePlays?.((plays) => void s.listenedMany(plays));
  ctx.library.onLoved((t, loved) => void s.love(t, loved));
  ctx.ui.addSettingsSection((el) => settings(ctx, s, el));
  // Send what's left from last time.
  s.flushSoon(0);
}

export function deactivate() {
  scrobbler?.stop();
  scrobbler = null;
}

/**
 * @param {PluginContext} ctx
 * @param {Scrobbler} s
 * @param {HTMLElement} el
 */
function settings(ctx, s, el) {
  const { h, button, toast } = ctx.ui;
  let signingIn = false;
  const run = (fn) => (...a) => fn(...a).catch((e) => toast(String(e?.message ?? e), true));

  /** The service name column, so both rows line up. */
  const label = (text, cls) => h("span", { class: cls, style: "min-width: 110px" }, text);

  const render = async () => {
    const st = await s.status();
    if (!el.isConnected && el.dataset.drawn) return;
    const rules = s.rules();

    const lastfm = h("div", { class: "row" });
    let lovesNote = null;
    if (st.lastfmUser !== null) {
      lastfm.append(
        label(`Last.fm: signed in as ${st.lastfmUser || "you"}`),
        button("Import loved songs", run(importLoved)),
        button("Sign out", run(() => s.disconnect("lastfm"))),
      );
      if (st.lovesRefused) {
        lovesNote = h(
          "p",
          { style: "margin: 0" },
          "Last.fm only takes hearts from apps with a paid account since December 2026, so yours stay in Honeycomb. Your plays still arrive.",
        );
      }
    } else if (!st.lastfmKey) {
      lastfm.append(
        label("Last.fm: this build has no Last.fm API key.", "muted"),
        button("Use my own key…", run(ownKey)),
      );
    } else if (signingIn) {
      lastfm.append(label("Last.fm: approve Honeycomb in the browser window that opened…"));
    } else {
      lastfm.append(label("Last.fm"), button("Sign in…", run(signInLastfm), true));
      if (st.lastfmKey === "own") lastfm.append(button("Forget my key", run(() => s.forgetOwnKey())));
    }

    const lb = h("div", { class: "row" });
    if (st.listenbrainzUser !== null) {
      lb.append(
        label(`ListenBrainz: signed in as ${st.listenbrainzUser || "you"}`),
        button("Sign out", run(() => s.disconnect("listenbrainz"))),
      );
    } else {
      const token = h("input", { type: "password", class: "input", placeholder: "User token", autocomplete: "off" });
      const connect = run(async () => {
        if (!token.value.trim()) return;
        toast(`ListenBrainz: signed in as ${await s.listenbrainzConnect(token.value)}`);
      });
      token.addEventListener("keydown", (e) => {
        if (e.key === "Enter") connect();
      });
      lb.append(label("ListenBrainz"), token, button("Connect", connect, true));
    }

    const spokenBox = h("input", {
      type: "checkbox",
      checked: rules.spoken,
      onchange: run((e) => s.setSkipSpoken(e.target.checked)),
    });
    const genreItems = rules.genres.map((g) => {
      const rm = button("×", run(() => s.removeSkipGenre(g)));
      rm.title = `Remove ${g}`;
      rm.setAttribute("style", "padding: 2px 7px");
      return h("span", { class: "row", style: "gap: 4px" }, g, rm);
    });
    const folderItems = rules.folders.map((f) =>
      h(
        "div",
        { class: "row", style: "padding-left: 118px" },
        h("span", { style: "flex: 1; min-width: 0; word-break: break-all", title: f }, f),
        button("Remove", run(() => s.removeSkipFolder(f))),
      ),
    );
    const dontScrobble = h(
      "div",
      { style: "display: flex; flex-direction: column; gap: 6px; margin-top: 4px" },
      h("strong", {}, "Don't scrobble"),
      h("label", { class: "check" }, spokenBox, "Audiobooks and podcasts"),
      h("div", { class: "row" }, label("Genres"), ...genreItems, button("Add genre…", run(addGenre))),
      h("div", { class: "row" }, label("Folders"), button("Add folder…", run(addFolder))),
      ...folderItems,
    );

    const notes = [];
    if (st.pending > 0) notes.push(h("p", { class: "muted" }, `${st.pending} scrobble${st.pending === 1 ? "" : "s"} waiting to be sent.`));
    if (st.error) notes.push(h("p", { class: "error" }, st.error));
    el.replaceChildren(
      h("div", { style: "display: flex; flex-direction: column; gap: 8px" }, lastfm, lovesNote, lb),
      ...notes,
      dontScrobble,
      h(
        "p",
        { class: "muted" },
        "Songs longer than 30 seconds are scrobbled once you've heard half of them or 4 minutes. Scrobbles made offline are kept and sent later. Plays from a Rockbox player are scrobbled when you sync it, if this plugin is on. ",
        !st.lovesRefused && "Loving a song in Honeycomb loves it on Last.fm too, even for songs you don't scrobble. ",
        "For ListenBrainz, copy your user token from listenbrainz.org/settings.",
      ),
    );
    el.dataset.drawn = "1";
  };

  const signInLastfm = async () => {
    const { token, url } = await s.lastfmBegin();
    signingIn = true;
    await render();
    await ctx.openUrl(url);
    // Wait for the approval in the browser, for up to 5 minutes or until Settings closes.
    const until = Date.now() + 5 * 60_000;
    try {
      while (Date.now() < until && el.isConnected) {
        await new Promise((r) => setTimeout(r, 3000));
        const user = await s.lastfmFinish(token);
        if (user !== null) {
          toast(`Last.fm: signed in as ${user || "you"}`);
          return;
        }
      }
    } finally {
      signingIn = false;
      await render();
    }
  };

  // Pull only: Last.fm keeps no record of unloves, so syncing back and forth would bring them back.
  const importLoved = async () => {
    const loved = await s.lovedOnLastfm();
    const ids = [...new Set((await ctx.library.match(loved)).filter((id) => id != null))];
    if (ids.length) await ctx.library.setLoved(ids, true);
    toast(`Loved ${ids.length.toLocaleString()} of ${loved.length.toLocaleString()} songs from Last.fm that are in your library.`);
  };

  const ownKey = async () => {
    await ctx.openUrl("https://www.last.fm/api/account/create");
    const key = await ctx.ui.prompt("Your Last.fm API key", "API key (from the page that opened)");
    if (!key?.trim()) return;
    const secret = await ctx.ui.prompt("Your Last.fm API key", "Shared secret");
    if (!secret?.trim()) return;
    await s.setOwnKey(key, secret);
    toast("Last.fm key saved. Sign in to start scrobbling.");
  };

  const addGenre = async () => {
    const genre = await ctx.ui.prompt("Don't scrobble genre", "Genre name (for example, Christmas or Soundtrack)");
    if (genre !== null) await s.addSkipGenre(genre);
  };

  const addFolder = async () => {
    const folder = await ctx.ui.prompt("Don't scrobble folder", "Paste the folder's path");
    if (folder !== null) await s.addSkipFolder(folder);
  };

  const stop = s.onChange(() => {
    if (el.isConnected || !el.dataset.drawn) void render();
    else stop();
  });
  void render();
}
