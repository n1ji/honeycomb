import { ask, open } from "@tauri-apps/plugin-dialog";
import { api, EqInfo, EqPreset, EqSettings } from "../api";
import { store } from "../store";
import { fmtDate, h, toast } from "../util";
import { run } from "./actions";
import { button, modal } from "./dialogs";
import { openColumnsCustomizer, openPlayerBarCustomizer, setLayoutSetting } from "./customize";
import { openImporter } from "./importer";
import { Mode, mode, setMode } from "./mode";
import { pluginsSection } from "./pluginsettings";
import { openAddServer, serverQuality, serverRows } from "./servers";

export const ACCENTS = ["#f5a623", "#e8590c", "#e03131", "#d6336c", "#ae3ec9", "#4c6ef5", "#1c7ed6", "#0ca678", "#74b816"];

/** Relative luminance of a #rrggbb color, 0 (black) to 1 (white). */
function luminance(hex: string): number {
  const [r, g, b] = [1, 3, 5].map((i) => {
    const c = parseInt(hex.slice(i, i + 2), 16) / 255;
    return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

/** Variables a custom background/secondary color overrides; cleared when both are unset. */
const CUSTOM_VARS = ["--bg", "--input-bg", "--panel", "--panel-2", "--border", "--text", "--muted", "--row-alt", "--hover", "--shadow", "color-scheme"];

/**
 * Apply theme, accent and custom colors from settings. Themes are CSS variable
 * sets keyed by data-theme; custom colors override them inline, and text and
 * borders follow the background's brightness so they stay readable.
 */
export function applyTheme() {
  const root = document.documentElement;
  root.dataset.theme = store.settings.theme || "system";
  root.style.setProperty("--accent", store.settings.accent || ACCENTS[0]);
  root.dataset.density = store.settings.density || "normal";

  const bg = store.settings.bgColor || "";
  const panel = store.settings.panelColor || "";
  for (const v of CUSTOM_VARS) root.style.removeProperty(v);
  if (!bg && !panel) return;

  const set = (k: string, v: string) => root.style.setProperty(k, v);
  if (bg) {
    set("--bg", bg);
    set("--input-bg", `color-mix(in srgb, ${bg} 85%, black)`);
  }
  if (panel) {
    set("--panel", panel);
    set("--panel-2", `color-mix(in srgb, ${panel} 92%, var(--text))`);
  }
  const light = luminance(bg || panel) > 0.4;
  set("--text", light ? "#1d1d20" : "#e7e7e9");
  set("--muted", light ? "#5f6067" : "#a0a1a8");
  set("--row-alt", light ? "rgba(0, 0, 0, 0.025)" : "rgba(255, 255, 255, 0.022)");
  set("--hover", light ? "rgba(0, 0, 0, 0.05)" : "rgba(255, 255, 255, 0.055)");
  set("--shadow", light ? "rgba(0, 0, 0, 0.18)" : "rgba(0, 0, 0, 0.5)");
  set("--border", `color-mix(in srgb, var(--panel) 84%, var(--text))`);
  set("color-scheme", light ? "light" : "dark");
}

/** Current value of a theme color, as #rrggbb for a color input. */
function themeColor(cssVar: string): string {
  const probe = h("span", {});
  probe.style.color = `var(${cssVar})`;
  document.body.append(probe);
  const m = getComputedStyle(probe).color.match(/\d+(\.\d+)?/g) ?? ["0", "0", "0"];
  probe.remove();
  return "#" + m.slice(0, 3).map((n) => Math.round(Number(n)).toString(16).padStart(2, "0")).join("");
}

async function setSetting(key: string, value: string) {
  store.settings[key] = value;
  applyTheme();
  store.emit("settings");
  await api.setSetting(key, value);
}

function lyricsToggle(): HTMLElement {
  const box = h("input", { type: "checkbox", checked: store.settings.lyricsOnline !== "off" });
  box.addEventListener("change", () => run(() => setSetting("lyricsOnline", box.checked ? "on" : "off")));
  return h("label", { class: "check" }, box, "Look up lyrics online");
}

function replayGainSection(): HTMLElement[] {
  const modes = ["off", "track", "album"];
  const select = h("select", { class: "input" });
  for (const [k, label] of [
    ["off", "Off"],
    ["track", "Track: every song at the same loudness"],
    ["album", "Album: keep the loudness differences within an album"],
  ]) {
    select.append(h("option", { value: k, selected: (store.settings.replayGain || "off") === k }, label));
  }
  select.addEventListener("change", () =>
    run(async () => {
      store.settings.replayGain = select.value;
      store.emit("settings");
      await api.cmd("replayGain", modes.indexOf(select.value));
    }),
  );
  return [
    h("h3", {}, "Playback"),
    h("label", { class: "field inline" }, h("span", {}, "ReplayGain"), select),
    h(
      "p",
      { class: "muted" },
      "Evens out the volume between songs using the ReplayGain tags in your files, without changing the files. Songs without the tags play as they are; a ReplayGain scanner can add them.",
    ),
  ];
}

let cachedEqInfo: EqInfo | null = null;
async function getEqInfo(): Promise<EqInfo> {
  if (!cachedEqInfo) cachedEqInfo = await api.eqInfo();
  return cachedEqInfo;
}

function savedEq(bandsCount: number): EqSettings {
  const fallback: EqSettings = { enabled: false, preamp: 0, bands: Array<number>(bandsCount).fill(0) };
  const raw = store.settings.eq;
  if (!raw) return fallback;
  try {
    const p = JSON.parse(raw) as Partial<EqSettings>;
    if (typeof p !== "object" || p === null) return fallback;
    const bands =
      Array.isArray(p.bands) && p.bands.length === bandsCount
        ? p.bands.map((v) => (typeof v === "number" && Number.isFinite(v) ? v : 0))
        : fallback.bands;
    return {
      enabled: Boolean(p.enabled),
      preamp: typeof p.preamp === "number" && Number.isFinite(p.preamp) ? p.preamp : 0,
      bands,
    };
  } catch {
    return fallback;
  }
}

function fmtFreq(hz: number): string {
  return hz >= 1000 ? `${+(hz / 1000).toFixed(1)}k` : String(Math.round(hz));
}

function fmtDb(db: number, unit = false): string {
  const v = Math.abs(db) < 0.05 ? 0 : db;
  const sign = v > 0 ? "+" : v < 0 ? "−" : "";
  const num = Number.isInteger(v) ? String(Math.abs(v)) : Math.abs(v).toFixed(1);
  return `${sign}${num}${unit ? " dB" : ""}`;
}

function matchPreset(eq: EqSettings, presets: EqPreset[]): string {
  const hit = presets.find(
    (p) => Math.abs(p.preamp - eq.preamp) < 0.05 && p.bands.every((g, i) => Math.abs(g - eq.bands[i]) < 0.05),
  );
  return hit ? hit.id : "custom";
}

function equalizerSection(info: EqInfo): HTMLElement[] {
  const eq = savedEq(info.freqs.length);

  // Coalesce rapid slider drags so IPC calls stay in order without piling up.
  let pending: EqSettings | null = null;
  let flushing = false;
  const push = () => {
    pending = { enabled: eq.enabled, preamp: eq.preamp, bands: [...eq.bands] };
    store.settings.eq = JSON.stringify(pending);
    if (flushing) return;
    flushing = true;
    run(async () => {
      try {
        while (pending) {
          const next = pending;
          pending = null;
          await api.setEq(next);
        }
      } finally {
        flushing = false;
      }
    });
  };

  const toggle = h("input", { type: "checkbox", checked: eq.enabled });
  const preset = h("select", { class: "input eq-preset", "aria-label": "Equalizer preset" });
  for (const p of info.presets) preset.append(h("option", { value: p.id }, p.name));
  const customOpt = h("option", { value: "custom", disabled: true }, "Custom");
  preset.append(customOpt);

  const preampInput = h("input", {
    type: "range",
    class: "eq-preamp-slider",
    min: info.minDb,
    max: info.maxDb,
    step: 0.5,
    value: eq.preamp,
    title: "Preamp (double-click to reset)",
  });
  const preampVal = h("span", { class: "eq-preamp-val muted" });

  const bandInputs: HTMLInputElement[] = [];
  const bandVals: HTMLElement[] = [];
  const bandsRow = h("div", { class: "eq-bands" });

  for (let i = 0; i < info.freqs.length; i++) {
    const freq = info.freqs[i];
    const val = h("span", { class: "eq-val muted" });
    const input = h("input", {
      type: "range",
      class: "eq-slider",
      min: info.minDb,
      max: info.maxDb,
      step: 0.5,
      value: eq.bands[i],
      "aria-label": `${fmtFreq(freq)} Hz`,
      title: `${fmtFreq(freq)} Hz (double-click to reset)`,
    });
    input.addEventListener("input", () => {
      eq.bands[i] = Number(input.value);
      sync();
      push();
    });
    input.addEventListener("dblclick", () => {
      eq.bands[i] = 0;
      sync();
      push();
    });
    bandInputs.push(input);
    bandVals.push(val);
    bandsRow.append(
      h(
        "div",
        { class: "eq-band" },
        val,
        h("div", { class: "eq-slider-wrap" }, input),
        h("span", { class: "eq-freq muted" }, fmtFreq(freq)),
      ),
    );
  }

  const panel = h(
    "div",
    { class: "eq-panel" },
    h("div", { class: "eq-preamp" }, h("span", {}, "Preamp"), preampInput, preampVal),
    bandsRow,
  );

  const sync = () => {
    toggle.checked = eq.enabled;
    panel.classList.toggle("off", !eq.enabled);
    const matched = matchPreset(eq, info.presets);
    customOpt.hidden = matched !== "custom";
    preset.value = matched;
    preampInput.value = String(eq.preamp);
    preampVal.textContent = fmtDb(eq.preamp, true);
    preampVal.classList.toggle("changed", Math.abs(eq.preamp) >= 0.05);
    for (let i = 0; i < bandInputs.length; i++) {
      bandInputs[i].value = String(eq.bands[i]);
      bandVals[i].textContent = fmtDb(eq.bands[i]);
      bandVals[i].classList.toggle("changed", Math.abs(eq.bands[i]) >= 0.05);
    }
  };

  toggle.addEventListener("change", () => {
    eq.enabled = toggle.checked;
    sync();
    push();
  });
  preset.addEventListener("change", () => {
    const p = info.presets.find((x) => x.id === preset.value);
    if (!p) return;
    eq.preamp = p.preamp;
    eq.bands = [...p.bands];
    sync();
    push();
  });
  preampInput.addEventListener("input", () => {
    eq.preamp = Number(preampInput.value);
    sync();
    push();
  });
  preampInput.addEventListener("dblclick", () => {
    eq.preamp = 0;
    sync();
    push();
  });

  const reset = button("Reset", () => {
    eq.preamp = 0;
    eq.bands = Array<number>(info.freqs.length).fill(0);
    sync();
    push();
  });

  sync();
  return [
    h(
      "div",
      { class: "eq-head" },
      h("label", { class: "check" }, toggle, "Equalizer"),
      h("div", { class: "row" }, preset, reset),
    ),
    panel,
    h("p", { class: "muted" }, "Off by default; when off, audio passes through untouched. Double-click any slider to reset it to 0 dB."),
  ];
}

/** The listening history switch, with how much is kept and a way to clear it. */
function listeningSection(): HTMLElement[] {
  const box = h("input", { type: "checkbox", checked: store.settings.listenLog === "on" });
  box.addEventListener("change", () => run(() => setSetting("listenLog", box.checked ? "on" : "off")));
  const count = h("span", { class: "muted" });
  const refresh = async () => {
    const n = await api.listenCount();
    count.textContent = `${n.toLocaleString()} song${n === 1 ? "" : "s"} recorded.`;
  };
  const clear = button("Clear history", () =>
    run(async () => {
      if (!(await ask("Delete the whole listening history? Play counts and ratings stay as they are.", { title: "Clear history", kind: "warning" }))) return;
      await api.clearListens();
      await refresh();
    }),
  );
  void refresh();
  return [
    h("h3", {}, "Listening history"),
    h("label", { class: "check" }, box, "Keep a listening history"),
    h(
      "p",
      { class: "muted" },
      "Off until you turn it on. Records which songs you play, when, and where in the song you skipped or stopped. It stays on this computer and isn't sent anywhere. Playlists that learn your taste will need it later.",
    ),
    h("div", { class: "row" }, count, clear),
  ];
}

/** A dropdown bound to a layout setting. `get` maps settings to the selected value. */
function layoutSelect(options: [string, string][], get: () => string, set: (v: string) => Promise<void>): HTMLSelectElement {
  const sel = h("select", { class: "input" });
  for (const [v, label] of options) sel.append(h("option", { value: v, selected: get() === v }, label));
  sel.addEventListener("change", () => run(() => set(sel.value)));
  return sel;
}

function layoutSection(m: { close: () => void }): HTMLElement[] {
  const sidebar = layoutSelect(
    [
      ["left", "Left"],
      ["right", "Right"],
    ],
    () => store.settings["layout.sidebarSide"] || "left",
    (v) => setLayoutSetting("layout.sidebarSide", v),
  );
  const np = layoutSelect(
    [
      ["right", "Right"],
      ["left", "Left"],
      ["off", "Hidden"],
    ],
    () => (store.settings.nowPlayingPanel === "off" ? "off" : store.settings["layout.npSide"] || "right"),
    async (v) => {
      await setLayoutSetting("nowPlayingPanel", v === "off" ? "off" : "");
      if (v !== "off") await setLayoutSetting("layout.npSide", v);
    },
  );
  const bar = layoutSelect(
    [
      ["bottom", "Bottom"],
      ["top", "Top"],
    ],
    () => store.settings["layout.playerBar"] || "bottom",
    (v) => setLayoutSetting("layout.playerBar", v),
  );
  const browserBox = h("input", { type: "checkbox", checked: store.settings.browser !== "off" });
  browserBox.addEventListener("change", () => run(() => setLayoutSetting("browser", browserBox.checked ? "" : "off")));
  const open = (fn: () => void) => () => {
    m.close();
    fn();
  };
  const iface = layoutSelect(
    [
      ["listening", "Listening: albums, artists and what's playing"],
      ["advanced", "Advanced: browser, columns, tags and Inbox"],
    ],
    mode,
    (v) => setMode(v as Mode),
  );
  return [
    h("h3", {}, "Layout"),
    h("label", { class: "field inline" }, h("span", {}, "Interface"), iface),
    h("label", { class: "field inline" }, h("span", {}, "Sidebar"), sidebar),
    h("label", { class: "field inline" }, h("span", {}, "Now Playing panel"), np),
    h("label", { class: "field inline" }, h("span", {}, "Player bar"), bar),
    h("label", { class: "check" }, browserBox, "Show the Genre / Artist / Album browser"),
    h(
      "div",
      { class: "row" },
      button("Customize player bar…", open(openPlayerBarCustomizer)),
      button("Customize columns…", open(openColumnsCustomizer)),
    ),
    h("p", { class: "muted" }, "Tip: drag track list headers to reorder columns, and right-click the headers or the player bar for more options."),
  ];
}

/**
 * Files removed from the Inbox. Checking rows (Shift-click for a range, or
 * "Select all" for everything the filter shows) and "Stop ignoring" brings
 * them back into the Inbox with a rescan.
 */
async function openIgnored() {
  const files = await api.ignoredFiles();
  const m = modal("Ignored files", { wide: true });
  const picked = new Set<string>();
  let shown = files;
  let last = -1;
  const filter = h("input", { type: "search", class: "input", placeholder: "Filter by name or folder" });
  const all = h("input", { type: "checkbox" });
  const list = h("ul", { class: "folders ignored-list" });
  const unignore = button("Stop ignoring", () =>
    run(async () => {
      await api.unignoreFiles([...picked]);
      m.close();
    }),
    true,
  );
  const render = () => {
    const q = filter.value.trim().toLowerCase();
    shown = q ? files.filter((f) => f.path.toLowerCase().includes(q)) : files;
    all.checked = shown.length > 0 && shown.every((f) => picked.has(f.path));
    unignore.disabled = picked.size === 0;
    unignore.textContent = picked.size ? `Stop ignoring ${picked.size.toLocaleString()}` : "Stop ignoring";
    list.replaceChildren(
      ...(shown.length
        ? shown.map((f, i) => {
            const box = h("input", { type: "checkbox" });
            box.checked = picked.has(f.path);
            box.addEventListener("click", (e) => {
              // Shift-click sets every row between the last click and this one.
              const range = e.shiftKey && last >= 0 ? shown.slice(Math.min(last, i), Math.max(last, i) + 1) : [f];
              for (const r of range) box.checked ? picked.add(r.path) : picked.delete(r.path);
              last = i;
              render();
            });
            // The file name, and only the folder it sits in; hover for the full path.
            const parts = f.path.split(/[\\/]/);
            const copy = h("button", { class: "btn ignored-copy", type: "button", title: "Copy the full path" }, "Copy path");
            copy.addEventListener("click", () =>
              run(async () => {
                await navigator.clipboard.writeText(f.path);
                toast("Path copied");
              }),
            );
            return h(
              "li",
              { title: f.path },
              h("label", { class: "ignored-row" }, box, h("span", {}, parts[parts.length - 1] || f.path), h("span", { class: "muted" }, parts[parts.length - 2] ?? "")),
              copy,
              h("span", { class: "muted ignored-date" }, fmtDate(f.ignoredAt)),
            );
          })
        : [h("li", { class: "muted" }, files.length ? "No ignored files match." : "No ignored files.")]),
    );
  };
  filter.addEventListener("input", () => {
    last = -1;
    render();
  });
  all.addEventListener("change", () => {
    for (const f of shown) all.checked ? picked.add(f.path) : picked.delete(f.path);
    render();
  });
  m.body.append(
    h("p", { class: "muted" }, "Files you removed from the Inbox. Honeycomb skips them when scanning; the files themselves were never touched. Bring them back and they show up in the Inbox again."),
    h("div", { class: "row" }, filter, h("label", { class: "ignored-all" }, all, h("span", {}, "Select all"))),
    list,
  );
  m.footer.append(button("Close", () => m.close()), unignore);
  render();
}

/** Shown only when a folder couldn't be watched, so new music there needs "Rescan now". */
function unwatchedNote(): HTMLElement {
  const p = h("p", { class: "muted" });
  p.style.display = "none";
  void api.unwatchedFolders().then((list) => {
    if (!list.length) return;
    const names = list.map(([f]) => f).join(", ");
    p.textContent = `New music in ${names} isn't noticed by itself (${list[0][1]}). Use Rescan now after adding songs there.`;
    p.title = list.map(([f, e]) => `${f}: ${e}`).join("\n");
    p.style.display = "";
  });
  return p;
}

/** "Unreadable files (N)…", shown only when there are some. */
function unreadableButton(): HTMLElement {
  const b = button("Unreadable files…", () => run(openUnreadable));
  b.style.display = "none";
  void api.unreadableFiles().then((files) => {
    if (!files.length) return;
    b.textContent = `Unreadable files (${files.length.toLocaleString()})…`;
    b.style.display = "";
  });
  return b;
}

/** Files the scanner couldn't read, with the reason. Rescans skip them until the file changes. */
async function openUnreadable() {
  const files = await api.unreadableFiles();
  const m = modal("Files that couldn't be read", { wide: true });
  const list = h(
    "ul",
    { class: "folders ignored-list" },
    ...files.map((f) => {
      const parts = f.path.split(/[\\/]/);
      const copy = h("button", { class: "btn ignored-copy", type: "button", title: "Copy the full path" }, "Copy path");
      copy.addEventListener("click", () =>
        run(async () => {
          await navigator.clipboard.writeText(f.path);
          toast("Path copied");
        }),
      );
      return h(
        "li",
        { title: f.path },
        h(
          "div",
          { class: "unreadable-item" },
          h("div", { class: "ignored-row" }, h("span", {}, parts[parts.length - 1] || f.path), h("span", { class: "muted" }, parts[parts.length - 2] ?? "")),
          h("div", { class: "muted unreadable-why" }, f.error),
        ),
        copy,
      );
    }),
  );
  m.body.append(
    h("p", { class: "muted" }, "Honeycomb couldn't read these files, so they aren't in your library. Rescans skip them until a file changes, for example when a download finishes or you replace it."),
    list,
  );
  m.footer.append(
    button("Close", () => m.close()),
    button("Try all again", () =>
      run(async () => {
        await api.retryUnreadable();
        m.close();
      }),
      true,
    ),
  );
}

export async function openSettings() {
  const m = modal("Settings", { wide: true });

  // Library folders
  const folderList = h("ul", { class: "folders" });
  const serverOptions = h("div", { class: "server-options" });
  const renderFolders = async () => {
    const folders = await api.getFolders();
    if (folders.join("\n") !== store.folders.join("\n")) {
      store.folders = folders;
      store.emit("tracks");
    }
    const servers = await serverRows(renderFolders);
    serverOptions.replaceChildren(...(servers.length ? serverQuality(setSetting) : []));
    folderList.replaceChildren(
      ...servers,
      ...(folders.length || servers.length
        ? folders.map((f) =>
            h(
              "li",
              {},
              h("span", { title: f }, f),
              button("Remove", () =>
                run(async () => {
                  await api.removeFolder(f);
                  await renderFolders();
                }),
              ),
            ),
          )
        : [h("li", { class: "muted" }, "No folders yet.")]),
    );
  };

  const addFolder = () =>
    run(async () => {
      const dir = await open({ directory: true, multiple: false, title: "Add a music folder" });
      if (typeof dir !== "string") return;
      await api.addFolder(dir);
      await renderFolders();
    });

  // Appearance
  const theme = h("select", { class: "input" });
  for (const [k, label] of [
    ["system", "Match system"],
    ["dark", "Dark"],
    ["light", "Light"],
    ["midnight", "Midnight"],
  ]) {
    theme.append(h("option", { value: k, selected: (store.settings.theme || "system") === k }, label));
  }
  theme.addEventListener("change", () => run(() => setSetting("theme", theme.value)));

  const density = h("select", { class: "input" });
  for (const [k, label] of [
    ["normal", "Normal"],
    ["compact", "Compact"],
  ]) {
    density.append(h("option", { value: k, selected: (store.settings.density || "normal") === k }, label));
  }
  density.addEventListener("change", () => run(() => setSetting("density", density.value)));

  const swatches = h("div", { class: "swatches" });
  const custom = h("input", { type: "color", value: store.settings.accent || ACCENTS[0], title: "Custom color" });
  const renderSwatches = () => {
    const cur = store.settings.accent || ACCENTS[0];
    swatches.replaceChildren(
      ...ACCENTS.map((c) => {
        const s = h("button", {
          class: `swatch${c === cur ? " active" : ""}`,
          title: c,
          type: "button",
          onclick: () =>
            run(async () => {
              await setSetting("accent", c);
              custom.value = c;
              renderSwatches();
            }),
        });
        s.style.background = c;
        return s;
      }),
      custom,
    );
  };
  custom.addEventListener("input", () =>
    run(async () => {
      await setSetting("accent", custom.value);
      renderSwatches();
    }),
  );

  /** A color picker bound to a setting, with Reset back to the theme's color. */
  const colorSetting = (key: string, cssVar: string) => {
    const input = h("input", { type: "color", value: store.settings[key] || themeColor(cssVar) });
    input.addEventListener("input", () => run(() => setSetting(key, input.value)));
    const reset = button("Reset", () =>
      run(async () => {
        await setSetting(key, "");
        input.value = themeColor(cssVar);
      }),
    );
    return h("div", { class: "row" }, input, reset);
  };
  theme.addEventListener("change", () => {
    // Pickers that follow the theme show its new colors.
    for (const [key, cssVar, el] of colorRows) {
      if (!store.settings[key]) (el.querySelector("input") as HTMLInputElement).value = themeColor(cssVar);
    }
  });
  const colorRows: [string, string, HTMLElement][] = [
    ["bgColor", "--bg", colorSetting("bgColor", "--bg")],
    ["panelColor", "--panel", colorSetting("panelColor", "--panel")],
  ];

  const eqSlot = h("div", { class: "eq-section" });
  if (cachedEqInfo) {
    eqSlot.append(...equalizerSection(cachedEqInfo));
  } else {
    void run(async () => {
      const info = await getEqInfo();
      eqSlot.replaceChildren(...equalizerSection(info));
    });
  }

  m.body.append(
    h("h3", {}, "Library"),
    folderList,
    h(
      "div",
      { class: "row" },
      button("Add folder…", addFolder, true),
      button("Add a server…", () => openAddServer(() => run(renderFolders))),
      button("Rescan now", () => run(api.rescan)),
      button("Ignored files…", () => run(openIgnored)),
      unreadableButton(),
      button("Import from another player…", () => {
        m.close();
        openImporter();
      }),
    ),
    unwatchedNote(),
    serverOptions,
    h("p", { class: "muted" }, `${store.libraryCount().toLocaleString()} tracks in library. Honeycomb never moves or deletes your files.`),
    ...replayGainSection(),
    eqSlot,
    h("h3", {}, "Lyrics"),
    lyricsToggle(),
    h(
      "p",
      { class: "muted" },
      "Lyrics in the file, a .lrc file next to it or on your music server are always used. Online lookup asks LRCLIB (lrclib.net, a free lyrics database) for the rest, sending the song's title, artist, album and length.",
    ),
    ...listeningSection(),
    ...pluginsSection(),
    h("h3", {}, "Appearance"),
    h("label", { class: "field inline" }, h("span", {}, "Theme"), theme),
    h("label", { class: "field inline" }, h("span", {}, "Row density"), density),
    h("div", { class: "field inline" }, h("span", {}, "Accent color"), swatches),
    h("div", { class: "field inline" }, h("span", {}, "Background"), colorRows[0][2]),
    h("div", { class: "field inline" }, h("span", {}, "Secondary"), colorRows[1][2]),
    h("p", { class: "muted" }, "Background is the track list and browser; secondary is the sidebar, headers and panels. Text switches between light and dark to stay readable."),
    ...layoutSection(m),
  );
  m.footer.append(button("Done", m.close, true));
  renderSwatches();
  await renderFolders();
}
