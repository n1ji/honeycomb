// Endless queue plugin: watches the queue and tops it up before it runs out.

import { genresOf, pick } from "./picker.js";

/** @typedef {import("../../src/plugin-api").PluginContext} PluginContext */

const AHEAD = 10;

let timer = 0;
let stopped = false;

/** @param {PluginContext} ctx */
export function activate(ctx) {
  const { settings, ui } = ctx;
  const skipped = new Set();
  let busy = false;
  let again = false;
  /** How long the queue was when songs were last added, until they show up in it. */
  let awaiting = null;
  let playing = null;

  const isOn = () => settings.get("on") === "1";

  const topUp = async () => {
    const q = await ctx.player.queue();
    if (q.trackIds.length !== awaiting) awaiting = null;
    if (!isOn() || stopped || awaiting !== null || q.current === null || q.repeat !== "off") return;
    if (q.trackIds.length - 1 - q.current >= AHEAD) return;
    const ids = pick(await ctx.library.tracks({ listed: true }), {
      queue: q.trackIds,
      count: AHEAD,
      familiar: Number(settings.get("familiar") ?? 50),
      genre: settings.get("genre") ?? "",
      lovedOnly: settings.get("lovedOnly") === "1",
      skipped,
      now: Date.now() / 1000,
    });
    if (!ids.length || !isOn() || stopped) return;
    // The player adds them a moment after enqueue() returns.
    awaiting = q.trackIds.length;
    await ctx.player.enqueue(ids);
    clearTimeout(timer);
    timer = setTimeout(() => {
      awaiting = null;
      void check();
    }, 3000);
  };

  const check = async () => {
    again = true;
    if (busy) return;
    busy = true;
    try {
      while (again) {
        again = false;
        await topUp();
      }
    } finally {
      busy = false;
    }
  };

  ctx.player.onQueue(check);
  ctx.player.onNowPlaying((t) => {
    if (playing !== null && playing !== t.id) skipped.add(playing);
    playing = t.id;
    skipped.delete(t.id);
  });
  ctx.player.onListened((t) => {
    if (playing === t.id) playing = null;
  });

  const item = ui.addSidebarItem({ label: "Endless queue", icon: "∞", onClick: () => setOn(!isOn()) });
  const showState = () => item.setBadge(isOn() ? "on" : "");
  const redraws = new Set();
  const setOn = async (on) => {
    await settings.set("on", on ? "1" : "0");
    showState();
    redraws.forEach((fn) => fn());
    ui.toast(on ? "Endless queue is on. Play something and it keeps going." : "Endless queue is off. Songs already added stay in the queue.");
    await check();
  };
  showState();

  ui.addSettingsSection(async (el) => {
    const { h } = ui;
    const tracks = await ctx.library.tracks({ listed: true });
    const genres = [...new Set(tracks.flatMap((t) => genresOf(t.genre)))].sort((a, b) => a.localeCompare(b));
    const chosen = settings.get("genre") ?? "";
    if (chosen && chosen !== "same" && !genres.includes(chosen)) genres.unshift(chosen);

    const on = h("input", { type: "checkbox", checked: isOn(), onchange: (e) => setOn(e.target.checked) });
    const loved = h("input", {
      type: "checkbox",
      checked: settings.get("lovedOnly") === "1",
      onchange: (e) => settings.set("lovedOnly", e.target.checked ? "1" : "0"),
    });
    const genre = h(
      "select",
      { class: "input", onchange: (e) => settings.set("genre", e.target.value) },
      ...[["", "Any genre"], ["same", "Same as the last song"], ...genres.map((g) => [g, g])].map(([value, text]) =>
        h("option", { value, ...(value === chosen ? { selected: true } : {}) }, text),
      ),
    );
    const familiar = h("input", {
      type: "range",
      min: 0,
      max: 100,
      value: settings.get("familiar") ?? "50",
      title: "How familiar the songs are",
      onchange: (e) => settings.set("familiar", e.target.value),
    });
    const redraw = () => {
      if (el.isConnected) on.checked = isOn();
      else redraws.delete(redraw);
    };
    redraws.add(redraw);

    el.replaceChildren(
      h("label", { class: "check" }, on, "Keep adding songs when the queue runs low"),
      h("div", { class: "row" }, h("span", {}, "Hardly played"), familiar, h("span", {}, "Old favorites")),
      h("label", { class: "row" }, h("span", {}, "Genre"), genre),
      h("label", { class: "check" }, loved, "Only songs with a heart"),
      h("p", { class: "muted" }, "Your own picks play first. Changes count for the next songs added. It waits while repeat is on."),
    );
  });

  void check();
}

export function deactivate() {
  stopped = true;
  clearTimeout(timer);
}
