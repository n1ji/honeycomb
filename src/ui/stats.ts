import { api, ListeningStats, RankedTrack, StatsRange } from "../api";
import { store } from "../store";
import { fmtTotal, h } from "../util";
import { run } from "./actions";
import { button, modal } from "./dialogs";

const RANGES: [StatsRange, string][] = [
  ["week", "This week"],
  ["month", "This month"],
  ["year", "This year"],
  ["all", "All time"],
];

export interface StatsNav {
  artist: (name: string) => void;
  album: (artist: string, album: string) => void;
}

const plural = (n: number, word: string) => `${n.toLocaleString()} ${word}${n === 1 ? "" : "s"}`;

/** Listening stats modal: totals, skip rate, top artists/albums/songs, and most skipped. */
export function openStats(nav?: StatsNav) {
  const m = modal("Listening stats", { wide: true });
  m.el.classList.add("stats");

  let range: StatsRange = "month";
  let loadGen = 0;
  const chips = h("div", { class: "health-cats" });
  chips.hidden = store.settings.listenLog !== "on";
  const content = h("div", { class: "stats-body" });

  const goArtist = (name: string) => {
    m.close();
    if (nav) nav.artist(name);
    else void run(() => store.showFiltered({ artist: name }));
  };

  const goAlbum = (artist: string, album: string) => {
    m.close();
    if (nav) nav.album(artist, album);
    else void run(() => store.showFiltered({ artist, album }));
  };

  const playTrack = (trackId: number) => {
    void run(() => api.load([trackId], 0));
  };

  const enableLogging = () =>
    button(
      "Turn on listening history",
      () =>
        run(async () => {
          store.settings.listenLog = "on";
          await api.setSetting("listenLog", "on");
          await load();
        }),
      true,
    );

  function renderChips() {
    chips.replaceChildren(
      ...RANGES.map(([key, label]) =>
        h(
          "button",
          {
            type: "button",
            class: `chip${range === key ? " on" : ""}`,
            onclick: () => {
              if (range === key) return;
              range = key;
              renderChips();
              void load();
            },
          },
          label,
        ),
      ),
    );
  }

  function section(title: string, items: HTMLElement[]): HTMLElement | null {
    if (!items.length) return null;
    return h("div", { class: "stats-section" }, h("h3", {}, title), h("ol", { class: "stats-list" }, ...items));
  }

  function trackRow(t: RankedTrack, metric: string): HTMLElement {
    return h(
      "li",
      { class: "stats-row", title: "Play", onclick: () => playTrack(t.trackId) },
      h("span", { class: "stats-main" }, h("span", { class: "stats-name" }, t.title || "Untitled"), t.artist ? h("span", { class: "muted" }, ` — ${t.artist}`) : null),
      h("span", { class: "stats-meta muted" }, metric),
    );
  }

  function render(s: ListeningStats) {
    if (!s.loggingEnabled && s.totalRecorded === 0) {
      chips.hidden = true;
      content.replaceChildren(
        h(
          "div",
          { class: "stats-empty" },
          h("p", { class: "muted" }, "Listening history is off. Turn it on to track your stats — everything stays on this computer."),
          enableLogging(),
        ),
      );
      return;
    }
    chips.hidden = false;

    const parts: (HTMLElement | null)[] = [];
    if (!s.loggingEnabled) {
      parts.push(
        h(
          "div",
          { class: "stats-banner row" },
          h("span", { class: "muted" }, "Listening history is paused. Showing what was recorded before."),
          enableLogging(),
        ),
      );
    }

    if (s.plays === 0 && s.skips === 0) {
      const hint = range !== "all" && s.totalRecorded > 0 ? " Try All time to see older history." : "";
      parts.push(h("p", { class: "muted health-empty" }, `No listening history in this period yet.${hint}`));
      content.replaceChildren(...parts.filter((x): x is HTMLElement => x !== null));
      return;
    }

    const stat = (value: string, label: string) =>
      h("div", { class: "stats-card" }, h("div", { class: "stats-val" }, value), h("div", { class: "stats-lbl muted" }, label));

    parts.push(
      h(
        "div",
        { class: "stats-summary" },
        stat(fmtTotal(s.totalSeconds), "Listening time"),
        stat(s.plays.toLocaleString(), s.plays === 1 ? "Play" : "Plays"),
        stat(s.skips.toLocaleString(), s.skips === 1 ? "Skip" : "Skips"),
        stat(`${Math.round(s.skipRate * 100)}%`, "Skip rate"),
      ),
    );

    const grid = h(
      "div",
      { class: "stats-grid" },
      section(
        "Top artists",
        s.topArtists.map((a) =>
          h(
            "li",
            { class: "stats-row", onclick: () => goArtist(a.artist) },
            h("span", { class: "stats-main stats-name" }, a.artist),
            h("span", { class: "stats-meta muted" }, `${plural(a.plays, "play")} · ${fmtTotal(a.seconds)}`),
          ),
        ),
      ),
      section(
        "Top albums",
        s.topAlbums.map((a) =>
          h(
            "li",
            { class: "stats-row", onclick: () => goAlbum(a.artist, a.album) },
            h("span", { class: "stats-main" }, h("span", { class: "stats-name" }, a.album), a.artist ? h("span", { class: "muted" }, ` — ${a.artist}`) : null),
            h("span", { class: "stats-meta muted" }, plural(a.plays, "play")),
          ),
        ),
      ),
      section(
        "Top songs",
        s.topTracks.map((t) => trackRow(t, plural(t.plays, "play"))),
      ),
      section(
        "Most skipped",
        s.mostSkipped.map((t) => trackRow(t, plural(t.skips, "skip"))),
      ),
    );
    parts.push(grid);
    content.replaceChildren(...parts.filter((x): x is HTMLElement => x !== null));
  }

  async function load() {
    const gen = ++loadGen;
    content.replaceChildren(h("p", { class: "muted health-empty" }, "Loading…"));
    try {
      const s = await api.listeningStats(range);
      if (gen !== loadGen) return;
      render(s);
    } catch (e) {
      if (gen === loadGen) content.replaceChildren(h("p", { class: "error" }, String(e)));
    }
  }

  m.body.replaceChildren(chips, content);
  m.footer.replaceChildren(button("Close", m.close));
  renderChips();
  void load();
}
