// Sound analysis plugin: has Honeycomb measure songs while it's on.

/** @typedef {import("../../src/plugin-api").PluginContext} PluginContext */

const SETTLE = 10_000;

/** @type {PluginContext | null} */
let ctx = null;
let timer = 0;

/** @param {PluginContext} c */
export async function activate(c) {
  ctx = c;
  const { h } = c.ui;
  let progress = { done: 0, total: 0, running: false };
  const draws = new Set();

  c.analysis.onProgress((p) => {
    progress = p;
    draws.forEach((draw) => draw());
  });
  // New songs, and server songs that were kept offline. With nothing left to
  // measure a start changes nothing, so this doesn't go round in circles.
  c.library.onChange(() => {
    clearTimeout(timer);
    timer = setTimeout(() => c.analysis.start(), SETTLE);
  });

  c.ui.addSettingsSection((el) => {
    const status = h("p", {});
    const draw = async () => {
      if (!el.isConnected) return draws.delete(draw);
      const tracks = await c.library.tracks({ listed: true });
      const known = tracks.filter((t) => t.bpm).length;
      status.textContent =
        `${known.toLocaleString()} of ${tracks.length.toLocaleString()} songs have a BPM.` +
        (progress.running ? ` Measuring ${progress.done.toLocaleString()} of ${progress.total.toLocaleString()}…` : "");
    };
    el.replaceChildren(
      status,
      h(
        "p",
        { class: "muted" },
        "Songs on this computer are measured in the background. Server songs are measured once they're kept offline or you've streamed them; nothing is downloaded for it. Right-click the column headers to show BPM.",
      ),
    );
    draws.add(draw);
    void draw();
  });

  await c.analysis.start();
}

export async function deactivate() {
  clearTimeout(timer);
  await ctx?.analysis.stop();
}
