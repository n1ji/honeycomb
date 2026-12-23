// Endless queue plugin: watches the queue and tops it up before it runs out.

import { curveAtEnd, curveTarget, genresOf, hardnessOf, hasSound, pickWithReasons, PRESETS } from "./picker.js";

/** @typedef {import("../../src/plugin-api").PluginContext} PluginContext */

const AHEAD = 10;
const HARDNESS_STEP = 15;
const TEMPO_STEP = 1.15;

const LABEL_STYLE = "width: 9.6em; flex-shrink: 0; white-space: nowrap";
const SLIDER_STYLE = "width: 136px; flex-shrink: 0; margin: 0";
const SELECT_STYLE = "flex: 0 1 auto; min-width: 0";

const PRESET_LABELS = [
  ["balanced", "Balanced"],
  ["guitars", "Heavy guitars"],
  ["drums", "Hard-hitting drums"],
  ["dense", "Loud & dense"],
  ["custom", "Custom"],
];

const DIRECTION_LABELS = [
  ["steady", "Keep it steady"],
  ["up", "Build up"],
  ["down", "Wind down"],
];

let timer = 0;
let stopped = false;
let menuItem = null;
let openModal = null;

/** @param {PluginContext} ctx */
export function activate(ctx) {
  stopped = false;
  const { settings, ui } = ctx;
  const skipped = new Set();
  /** Counted multiset of trackIds enqueued by Endless Queue (for safe removal on nudges). */
  const autoCounts = new Map();
  let busy = false;
  let again = false;
  /** Predicate that becomes true once our in-flight queue mutation has landed in `onQueue`. */
  let awaiting = null;
  let playing = null;

  /** Cached listed tracks & sorted genres, invalidated only on `ctx.library.onChange`. */
  let cachedTracks = null;
  let cachedGenres = null;

  /** Session-only anchored nudge state (never persisted; prevents runaway drift). */
  let nudgeHardness = 0;
  let nudgeTempo = 1;
  let nudgeBaseHardness = null;
  let nudgeBaseBpm = null;

  /** Session-only direction curve state (never persisted). */
  /** @type {"steady" | "up" | "down"} */
  let direction = "steady";
  /** @type {number | null} */
  let curveBaseHardness = null;
  /** @type {number | null} */
  let curveBaseBpm = null;
  /** @type {{ grit: number, punch: number, density: number } | null} */
  let curveBaseSound = null;
  let curveStep = 0;
  /** Upcoming auto-added tracks belonging to the active curve (subset of `autoCounts`). */
  const curveAutoCounts = new Map();
  /** Counts of trackIds in `q.trackIds[0..q.current]` at the last reconcile during a curve. */
  const lastPlayedCounts = new Map();

  const isOn = () => settings.get("on") === "1";
  const forgottenAlbums = () => settings.get("forgottenAlbums") === "1";
  const hardnessMode = () => (settings.get("hardnessMode") === "target" ? "target" : "follow");
  const hardnessTarget = () => Number(settings.get("hardnessTarget") ?? 50);
  const hardnessPreset = () => settings.get("hardnessPreset") ?? "balanced";
  const weights = () => ({
    grit: Number(settings.get("wGrit") ?? PRESETS.balanced.grit),
    punch: Number(settings.get("wPunch") ?? PRESETS.balanced.punch),
    density: Number(settings.get("wDensity") ?? PRESETS.balanced.density),
  });

  const getTracks = async () => {
    if (!cachedTracks) cachedTracks = await ctx.library.tracks({ listed: true });
    return cachedTracks;
  };

  const getGenres = async () => {
    if (!cachedGenres) {
      const tracks = await getTracks();
      cachedGenres = [...new Set(tracks.flatMap((t) => genresOf(t.genre)))].sort((a, b) => a.localeCompare(b));
    }
    return cachedGenres;
  };

  ctx.library.onChange?.(() => {
    cachedTracks = null;
    cachedGenres = null;
  });

  const armAwaiting = (isDone) => {
    awaiting = isDone;
    clearTimeout(timer);
    timer = setTimeout(() => {
      awaiting = null;
      void check();
    }, 3000);
  };

  const snapshotPlayed = (q) => {
    lastPlayedCounts.clear();
    if (q.current === null || !q.trackIds.length) return;
    const end = Math.min(q.current, q.trackIds.length - 1);
    for (let i = 0; i <= end; i++) {
      const id = q.trackIds[i];
      lastPlayedCounts.set(id, (lastPlayedCounts.get(id) ?? 0) + 1);
    }
  };

  const reconcileAutoCounts = (q) => {
    if (q.current === null || !q.trackIds.length) {
      autoCounts.clear();
      if (curveAutoCounts.size) {
        let removed = 0;
        for (const n of curveAutoCounts.values()) removed += n;
        curveStep = Math.max(0, curveStep - removed);
        curveAutoCounts.clear();
      }
      lastPlayedCounts.clear();
      return;
    }
    if (!autoCounts.size && !curveAutoCounts.size) {
      if (direction !== "steady") snapshotPlayed(q);
      return;
    }
    const present = new Map();
    for (let i = q.current + 1; i < q.trackIds.length; i++) {
      const id = q.trackIds[i];
      present.set(id, (present.get(id) ?? 0) + 1);
    }
    for (const [id, count] of autoCounts) {
      const kept = Math.min(count, present.get(id) ?? 0);
      if (kept > 0) autoCounts.set(id, kept);
      else autoCounts.delete(id);
    }
    if (curveAutoCounts.size) {
      const nowPlayed = new Map();
      const end = Math.min(q.current, q.trackIds.length - 1);
      for (let i = 0; i <= end; i++) {
        const id = q.trackIds[i];
        nowPlayed.set(id, (nowPlayed.get(id) ?? 0) + 1);
      }
      let removed = 0;
      for (const [id, count] of curveAutoCounts) {
        const kept = Math.min(count, present.get(id) ?? 0);
        const dropped = count - kept;
        if (dropped > 0) {
          const newlyPlayed = Math.max(0, (nowPlayed.get(id) ?? 0) - (lastPlayedCounts.get(id) ?? 0));
          removed += Math.max(0, dropped - newlyPlayed);
        }
        if (kept > 0) curveAutoCounts.set(id, kept);
        else curveAutoCounts.delete(id);
      }
      if (removed > 0) curveStep = Math.max(0, curveStep - removed);
      lastPlayedCounts.clear();
      for (const [id, c] of nowPlayed) lastPlayedCounts.set(id, c);
    } else if (direction !== "steady") {
      snapshotPlayed(q);
    }
  };

  const upcomingAutoIndices = (q) => {
    if (q.current === null || !autoCounts.size) return [];
    const remaining = new Map(autoCounts);
    const indices = [];
    for (let i = q.trackIds.length - 1; i > q.current; i--) {
      const id = q.trackIds[i];
      const left = remaining.get(id) ?? 0;
      if (left > 0) {
        indices.push(i);
        remaining.set(id, left - 1);
      }
    }
    return indices;
  };

  const recordAutoAdded = (ids, forCurve = false) => {
    for (const id of ids) {
      autoCounts.set(id, (autoCounts.get(id) ?? 0) + 1);
      if (forCurve) curveAutoCounts.set(id, (curveAutoCounts.get(id) ?? 0) + 1);
    }
    if (forCurve) curveStep += ids.length;
  };

  const atCurveEnd = () =>
    direction !== "steady" &&
    curveBaseHardness !== null &&
    curveAtEnd(direction, curveBaseHardness, curveBaseBpm, curveStep, nudgeHardness, nudgeTempo);

  const shiftSound = (s, by) => {
    const move = (v) => Math.max(0, Math.min(100, v + by));
    return { grit: move(s.grit), punch: move(s.punch), density: move(s.density) };
  };

  const curvePickOpts = (count) => {
    if (direction === "steady" || curveBaseHardness === null) return {};
    const targets = [];
    for (let i = 1; i <= count; i++) {
      targets.push(curveTarget(direction, curveBaseHardness, curveBaseBpm, curveStep + i, nudgeHardness, nudgeTempo));
    }
    return { targets, direction, baseHardness: curveBaseHardness, baseSound: curveBaseSound && shiftSound(curveBaseSound, nudgeHardness) };
  };

  const pickOpts = (q, extra = {}) => ({
    queue: q.trackIds,
    count: AHEAD,
    familiar: Number(settings.get("familiar") ?? 50),
    genre: settings.get("genre") ?? "",
    lovedOnly: settings.get("lovedOnly") === "1",
    forgottenAlbums: forgottenAlbums(),
    skipped,
    now: Date.now() / 1000,
    hardnessMode: hardnessMode(),
    hardnessTarget: hardnessTarget(),
    weights: weights(),
    nudgeHardness,
    nudgeTempo,
    nudgeBaseHardness,
    nudgeBaseBpm,
    ...extra,
  });

  const topUp = async () => {
    const q = await ctx.player.queue();
    if (awaiting !== null) {
      if (!awaiting(q)) return;
      awaiting = null;
      clearTimeout(timer);
    }
    const stepBefore = curveStep;
    reconcileAutoCounts(q);
    if (curveStep !== stepBefore) redrawAll();
    if (!isOn() || stopped || q.current === null || q.repeat !== "off") return;
    if (q.trackIds.length - 1 - q.current >= AHEAD) return;
    const tracks = await getTracks();
    if (!isOn() || stopped) return;
    if (direction !== "steady" && curveBaseHardness === null) {
      await anchorCurve(q);
      if (!isOn() || stopped) return;
    }
    const forCurve = direction !== "steady" && curveBaseHardness !== null;
    const picked = pickWithReasons(tracks, pickOpts(q, curvePickOpts(AHEAD)));
    if (!picked.length || !isOn() || stopped) return;
    const ids = picked.map((p) => p.id);
    const notes = Object.fromEntries(picked.map((p) => [p.id, p.why]));
    recordAutoAdded(ids, forCurve);
    if (forCurve) redrawAll();
    // The player adds them a moment after enqueue() returns.
    const prevLen = q.trackIds.length;
    armAwaiting((nextQ) => nextQ.trackIds.length !== prevLen);
    await ctx.player.enqueue(ids, false, notes);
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

  const redraws = new Set();
  const redrawAll = () => redraws.forEach((fn) => fn());

  const badgeText = () => {
    if (!isOn()) return "";
    if (direction === "up") return "on · ↗";
    if (direction === "down") return "on · ↘";
    if (nudgeHardness > 0 || nudgeTempo > 1.01) return "on · +";
    if (nudgeHardness < 0 || nudgeTempo < 0.99) return "on · −";
    return "on";
  };

  const nudgeSummary = () => {
    const parts = [];
    if (nudgeHardness > 0) parts.push(`Harder (+${nudgeHardness})`);
    else if (nudgeHardness < 0) parts.push(`Softer (${nudgeHardness})`);
    if (nudgeTempo > 1.01) parts.push(`Faster (+${Math.round((nudgeTempo - 1) * 100)}%)`);
    else if (nudgeTempo < 0.99) parts.push(`Slower (−${Math.round((1 - nudgeTempo) * 100)}%)`);
    if (direction !== "steady") {
      const head =
        (direction === "up" ? "Building up" : "Winding down") +
        (atCurveEnd() ? ", as far as it goes" : "");
      return parts.length ? `${head} · ${parts.join(", ")}` : head;
    }
    return parts.length ? `Nudge: ${parts.join(", ")}` : "No live nudge active.";
  };

  const clearCurve = () => {
    direction = "steady";
    curveBaseHardness = null;
    curveBaseBpm = null;
    curveBaseSound = null;
    curveStep = 0;
    curveAutoCounts.clear();
    lastPlayedCounts.clear();
  };

  const clearNudges = () => {
    nudgeHardness = 0;
    nudgeTempo = 1;
    nudgeBaseHardness = null;
    nudgeBaseBpm = null;
    clearCurve();
  };

  const replaceAutoUpcoming = async (q) => {
    const indices = upcomingAutoIndices(q);
    if (indices.length && ctx.player.remove) {
      let removedCurve = 0;
      for (const n of curveAutoCounts.values()) removedCurve += n;
      if (removedCurve > 0) curveStep = Math.max(0, curveStep - removedCurve);
      autoCounts.clear();
      curveAutoCounts.clear();
      if (removedCurve > 0) redrawAll();
      // Let the resulting `onQueue` event drive `topUp()` against the fresh post-removal queue.
      const prevLen = q.trackIds.length;
      armAwaiting((nextQ) => nextQ.trackIds.length !== prevLen);
      await ctx.player.remove(indices);
    } else {
      void check();
    }
  };

  const readAnchor = async (q) => {
    const tracks = await getTracks();
    const curId = q.current !== null ? q.trackIds[q.current] : undefined;
    const tailId = q.trackIds[q.trackIds.length - 1];
    let curTrack = null;
    let tailTrack = null;
    for (let i = 0; i < tracks.length && (!curTrack || !tailTrack); i++) {
      if (curId !== undefined && tracks[i].id === curId) curTrack = tracks[i];
      if (tailId !== undefined && tracks[i].id === tailId) tailTrack = tracks[i];
    }
    const w = weights();
    const heard = hasSound(curTrack) ? curTrack : hasSound(tailTrack) ? tailTrack : null;
    return {
      sound: heard && { grit: heard.grit, punch: heard.punch, density: heard.density },
      hardness: hardnessOf(curTrack, w) ?? hardnessOf(tailTrack, w) ?? 50,
      bpm: (curTrack?.bpm && curTrack.bpm > 0 ? curTrack.bpm : null) ?? (tailTrack?.bpm && tailTrack.bpm > 0 ? tailTrack.bpm : null),
    };
  };

  const anchorFromQueue = async (q) => {
    if (nudgeBaseHardness !== null && nudgeBaseBpm !== null) return;
    const a = await readAnchor(q);
    if (nudgeBaseHardness === null) nudgeBaseHardness = a.hardness;
    if (nudgeBaseBpm === null) nudgeBaseBpm = a.bpm;
  };

  const anchorCurve = async (q) => {
    const a = await readAnchor(q);
    const t = hardnessTarget();
    curveBaseHardness = hardnessMode() === "target" ? (Number.isFinite(t) ? t : 50) : a.hardness;
    curveBaseBpm = a.bpm;
    // With a hardness target, the climb starts there instead of at the song's own hardness.
    curveBaseSound = a.sound && shiftSound(a.sound, curveBaseHardness - hardnessOf(a.sound, weights()));
  };

  const setDirection = async (next) => {
    const val = next === "up" || next === "down" ? next : "steady";
    if (val === direction) return;
    const q = await ctx.player.queue();
    reconcileAutoCounts(q);
    clearCurve();
    direction = val;
    if (direction !== "steady" && q.trackIds.length) {
      snapshotPlayed(q);
      await anchorCurve(q);
    }
    showState();
    redrawAll();
    if (isOn()) await replaceAutoUpcoming(q);
  };

  const applyNudge = async (kind) => {
    const q = await ctx.player.queue();
    reconcileAutoCounts(q);
    if (kind === "reset") {
      clearNudges();
    } else {
      await anchorFromQueue(q);
      if (kind === "harder") nudgeHardness = Math.min(45, nudgeHardness + HARDNESS_STEP);
      else if (kind === "softer") nudgeHardness = Math.max(-45, nudgeHardness - HARDNESS_STEP);
      else if (kind === "faster") nudgeTempo = Math.min(1.45, Math.round(nudgeTempo * TEMPO_STEP * 100) / 100);
      else if (kind === "slower") nudgeTempo = Math.max(0.7, Math.round((nudgeTempo / TEMPO_STEP) * 100) / 100);
    }
    showState();
    redrawAll();
    if (isOn()) await replaceAutoUpcoming(q);
  };

  const startMoreLikeThis = async (trackId) => {
    clearNudges();
    if (!isOn()) await settings.set("on", "1");
    showState();
    redrawAll();
    const q = await ctx.player.queue();
    reconcileAutoCounts(q);
    const tracks = await getTracks();
    const picks = pickWithReasons(tracks, pickOpts(q, { seedId: trackId, moreLikeThis: true }));
    if (!picks.length) {
      ui.toast("No similar songs found in your library.");
      return;
    }
    const picked = picks.map((p) => p.id);
    const notes = Object.fromEntries(picks.map((p) => [p.id, p.why]));
    const isCurrent = q.current !== null && q.trackIds[q.current] === trackId;
    if (isCurrent) {
      const indices = upcomingAutoIndices(q);
      autoCounts.clear();
      recordAutoAdded(picked);
      armAwaiting((nextQ) => nextQ.current !== null && nextQ.trackIds[nextQ.current + 1] === picked[0]);
      if (indices.length && ctx.player.remove) {
        await ctx.player.remove(indices);
      }
      await ctx.player.enqueue(picked, true, notes);
      ui.toast("Queued similar songs next.");
    } else {
      autoCounts.clear();
      recordAutoAdded(picked);
      armAwaiting((nextQ) => nextQ.current === 0 && nextQ.trackIds[0] === trackId && nextQ.trackIds[1] === picked[0]);
      await ctx.player.play([trackId, ...picked], 0, notes);
      ui.toast("Playing more like this.");
    }
  };

  const setOn = async (on) => {
    await settings.set("on", on ? "1" : "0");
    if (!on) clearNudges();
    showState();
    redrawAll();
    ui.toast(on ? "Endless queue is on. Play something and it keeps going." : "Endless queue is off. Songs already added stay in the queue.");
    await check();
  };

  ctx.player.onQueue(() => {
    void check();
    redrawAll();
  });
  ctx.player.onNowPlaying((t) => {
    if (playing !== null && playing !== t.id) skipped.add(playing);
    playing = t.id;
    skipped.delete(t.id);
    redrawAll();
  });
  ctx.player.onListened((t) => {
    if (playing === t.id) playing = null;
  });

  const renderControls = async (el, { includeNudges = false } = {}) => {
    const { h } = ui;
    const genres = [...(await getGenres())];
    if (!el.isConnected) return;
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
      { class: "input", style: SELECT_STYLE, onchange: (e) => settings.set("genre", e.target.value) },
      ...[["", "Any genre"], ["same", "Same as the last song"], ...genres.map((g) => [g, g])].map(([value, text]) =>
        h("option", { value, ...(value === chosen ? { selected: true } : {}) }, text),
      ),
    );
    const familiar = h("input", {
      type: "range",
      min: 0,
      max: 100,
      value: settings.get("familiar") ?? "50",
      style: SLIDER_STYLE,
      title: "How familiar the songs are",
      onchange: (e) => settings.set("familiar", e.target.value),
    });
    const forgotten = h("input", {
      type: "checkbox",
      checked: forgottenAlbums(),
      onchange: async (e) => {
        await settings.set("forgottenAlbums", e.target.checked ? "1" : "0");
        redrawAll();
      },
    });

    const follow = h("input", {
      type: "checkbox",
      checked: hardnessMode() === "follow",
      onchange: async (e) => {
        await settings.set("hardnessMode", e.target.checked ? "follow" : "target");
        redrawAll();
      },
    });
    const targetVal = h("span", { class: "muted" }, String(hardnessTarget()));
    const targetSlider = h("input", {
      type: "range",
      min: 0,
      max: 100,
      value: String(hardnessTarget()),
      style: SLIDER_STYLE,
      title: "Target hardness (0–100)",
      oninput: (e) => (targetVal.textContent = e.target.value),
      onchange: async (e) => {
        await settings.set("hardnessMode", "target");
        await settings.set("hardnessTarget", e.target.value);
        redrawAll();
      },
    });

    const targetRow = h("div", { class: "row" }, h("span", { style: LABEL_STYLE }, "Soft"), targetSlider, h("span", {}, "Hard"), targetVal);

    const wCur = weights();
    const wGrit = h("input", { type: "range", min: 0, max: 100, value: String(wCur.grit), style: SLIDER_STYLE, title: "Grit weight" });
    const wPunch = h("input", { type: "range", min: 0, max: 100, value: String(wCur.punch), style: SLIDER_STYLE, title: "Punch weight" });
    const wDensity = h("input", { type: "range", min: 0, max: 100, value: String(wCur.density), style: SLIDER_STYLE, title: "Density weight" });

    const preset = h(
      "select",
      {
        class: "input",
        style: SELECT_STYLE,
        onchange: async (e) => {
          const val = e.target.value;
          await settings.set("hardnessPreset", val);
          if (Object.hasOwn(PRESETS, val)) {
            const p = PRESETS[val];
            await settings.set("wGrit", String(p.grit));
            await settings.set("wPunch", String(p.punch));
            await settings.set("wDensity", String(p.density));
            wGrit.value = String(p.grit);
            wPunch.value = String(p.punch);
            wDensity.value = String(p.density);
          }
          redrawAll();
        },
      },
      ...PRESET_LABELS.map(([value, text]) => h("option", { value, ...(value === hardnessPreset() ? { selected: true } : {}) }, text)),
    );

    const onWeightChange = (key) => async (e) => {
      await settings.set(key, e.target.value);
      await settings.set("hardnessPreset", "custom");
      preset.value = "custom";
      redrawAll();
    };
    wGrit.addEventListener("change", onWeightChange("wGrit"));
    wPunch.addEventListener("change", onWeightChange("wPunch"));
    wDensity.addEventListener("change", onWeightChange("wDensity"));

    const children = [h("label", { class: "check" }, on, "Keep adding songs when the queue runs low")];

    let nudgeInfo = null;
    let mltBtn = null;
    let dirSelect = null;
    const nudgeBtns = [];
    if (includeNudges) {
      mltBtn = ui.button("More like this", async () => {
        const q = await ctx.player.queue();
        if (q.current !== null && q.trackIds[q.current] !== undefined) {
          await startMoreLikeThis(q.trackIds[q.current]);
        }
      });
      dirSelect = h(
        "select",
        {
          class: "input",
          style: SELECT_STYLE,
          onchange: (e) => void setDirection(e.target.value),
        },
        ...DIRECTION_LABELS.map(([value, text]) => h("option", { value, ...(value === direction ? { selected: true } : {}) }, text)),
      );
      for (const [label, kind] of [
        ["Softer", "softer"],
        ["Harder", "harder"],
        ["Slower", "slower"],
        ["Faster", "faster"],
        ["Reset", "reset"],
      ]) {
        nudgeBtns.push(ui.button(label, () => void applyNudge(kind)));
      }
      nudgeInfo = h("p", { class: "muted" }, nudgeSummary());
      children.push(
        h("div", { class: "row" }, mltBtn),
        h("label", { class: "row", style: "flex-wrap: nowrap" }, h("span", { style: LABEL_STYLE }, "Direction"), dirSelect),
        h("div", { class: "row" }, ...nudgeBtns),
        nudgeInfo,
      );
    }

    children.push(
      h("label", { class: "check" }, follow, "Match the queue's hardness"),
      targetRow,
      h("label", { class: "row", style: "flex-wrap: nowrap" }, h("span", { style: LABEL_STYLE }, "What \"hard\" means"), preset),
      h("div", { class: "row" }, h("span", { style: LABEL_STYLE }, "Grit"), wGrit),
      h("div", { class: "row" }, h("span", { style: LABEL_STYLE }, "Punch"), wPunch),
      h("div", { class: "row" }, h("span", { style: LABEL_STYLE }, "Density"), wDensity),
      h("div", { class: "row", style: "flex-wrap: nowrap" }, h("span", { style: LABEL_STYLE }, "Hardly played"), familiar, h("span", { style: "white-space: nowrap" }, "Old favorites")),
      h(
        "label",
        {
          class: "check",
          title: "Leans towards songs you've never played, from albums where you gave a song a heart or at least 4 stars",
        },
        forgotten,
        "Dig up songs from albums I like",
      ),
      h("label", { class: "row", style: "flex-wrap: nowrap" }, h("span", { style: LABEL_STYLE }, "Genre"), genre),
      h("label", { class: "check" }, loved, "Only songs with a heart"),
      h("p", { class: "muted" }, "Your own picks play first. Changes count for the next songs added. It waits while repeat is on."),
    );

    const redraw = async () => {
      if (!el.isConnected) return redraws.delete(redraw);
      on.checked = isOn();
      forgotten.checked = forgottenAlbums();
      follow.checked = hardnessMode() === "follow";
      targetVal.textContent = String(hardnessTarget());
      // Unused while following the queue; moving it still takes over.
      const following = hardnessMode() === "follow";
      targetRow.setAttribute("style", following ? "opacity: 0.45" : "");
      targetRow.setAttribute("title", following ? "Not used while matching the queue. Move it to choose the hardness yourself." : "");
      if (nudgeInfo) nudgeInfo.textContent = nudgeSummary();
      if (dirSelect) {
        dirSelect.value = direction;
        dirSelect.disabled = !isOn();
      }
      for (const b of nudgeBtns) b.disabled = !isOn();
      if (mltBtn) {
        const q = await ctx.player.queue();
        mltBtn.disabled = q.current === null;
      }
    };
    redraws.add(redraw);
    el.replaceChildren(...children);
    void redraw();
  };

  const openPanel = () => {
    if (!ui.modal) return void setOn(!isOn());
    openModal?.close();
    const m = ui.modal("Endless queue", { onCancel: () => (openModal = null) });
    openModal = m;
    m.footer.replaceChildren(
      ui.button("Close", () => {
        m.close();
        openModal = null;
      }),
    );
    void renderControls(m.body, { includeNudges: true });
  };

  const item = ui.addSidebarItem({ label: "Endless queue", icon: "∞", onClick: openPanel });
  const showState = () => item.setBadge(badgeText());
  showState();

  menuItem = ui.addTrackMenuItem?.({
    label: "More like this",
    single: true,
    onClick: (ids) => {
      if (ids[0] !== undefined) void startMoreLikeThis(ids[0]);
    },
  });

  ui.addSettingsSection((el) => void renderControls(el, { includeNudges: false }));

  void check();
}

export function deactivate() {
  stopped = true;
  clearTimeout(timer);
  menuItem?.remove?.();
  menuItem = null;
  openModal?.close?.();
  openModal = null;
}
