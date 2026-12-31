import { listen } from "@tauri-apps/api/event";
import { api, QueueState, ServerSync, Signal, Tick } from "./api";
import { perfEnabled, runBenchmark } from "./perf";
import { loadPlugins, pluginFailures } from "./plugins";
import { store } from "./store";
import { $, modKey, toast } from "./util";
import { playPause, run } from "./ui/actions";
import { mountBrowser, mountToolbar } from "./ui/browser";
import { mountFireworks } from "./ui/fireworks";
import { mountNowPlaying, mountPlayerBar } from "./ui/playerbar";
import { applyLayout, mountSplitters } from "./ui/layout";
import { mountListening } from "./ui/listen";
import { applyMode, mode, toggleMode } from "./ui/mode";
import { offerNewYear } from "./ui/newyear";
import { checkRemoteQueue, mountRemoteQueueFocus } from "./ui/queueoffer";
import { tellMissing } from "./ui/servers";
import { applyTheme, openSettings } from "./ui/settings";
import { needsSetup, openSetup } from "./ui/setup";
import { mountSidebar } from "./ui/sidebar";
import { mountCovers } from "./ui/covers";
import { mountTrackList } from "./ui/tracklist";
import "./styles.css";

interface ScanProgress {
  done: number;
  total: number;
  current: string;
}
interface ScanFinished {
  addedOrUpdated: number;
  removed: number;
  errors: number;
  inboxed: number;
  /** Library folders that couldn't be read; nothing in them was removed. */
  unreachable: string[];
}
interface Played {
  id: number;
  playCountDelta: number;
  lastPlayed: number;
}

async function main() {
  const mainStart = performance.now();
  store.settings = await api.getSettings();
  applyTheme();
  matchMedia("(prefers-color-scheme: light)").addEventListener("change", applyTheme);
  applyLayout();
  applyMode();

  const sidebar = mountSidebar();
  mountToolbar();
  mountBrowser();
  mountTrackList();
  mountCovers();
  mountPlayerBar();
  mountNowPlaying();
  mountSplitters();
  const listening = mountListening();
  const setStatus = (text: string) => {
    sidebar.setStatus(text);
    listening.setStatus(text);
  };
  setStatus("");

  await listen<Tick>("player-tick", (e) => {
    store.tick = e.payload;
    if (e.payload.trackId !== null && store.remoteQueue) store.setRemoteQueue(null);
    store.emit("tick");
  });
  await listen<Signal | null>("player-signal", (e) => {
    store.signal = e.payload;
    store.emit("signal");
  });
  // trackIds is left out when the queue itself didn't change (volume, pause…).
  await listen<Omit<QueueState, "trackIds"> & { trackIds?: number[] }>("player-queue", (e) => {
    const prevError = store.queue.error;
    store.setQueue(e.payload);
    if (e.payload.error && e.payload.error !== prevError) toast(e.payload.error, true);
  });
  await listen<string>("player-error", (e) => toast(e.payload, true));
  await listen<Played>("track-played", (e) => {
    const t = store.tracks.get(e.payload.id);
    if (!t) return;
    store.updateTracks([{ ...t, playCount: t.playCount + e.payload.playCountDelta, lastPlayed: e.payload.lastPlayed }]);
  });

  let lastReload = 0;
  let reloadGap = 4000;
  let reloading = false;
  await listen<ScanProgress>("scan-progress", (e) => {
    const { done, total } = e.payload;
    setStatus(`Scanning… ${done.toLocaleString()} / ${total.toLocaleString()}`);
    // Show new music as it arrives on big first scans, without reloading
    // constantly: a big library waits longer between reloads.
    if (!reloading && Date.now() - lastReload > reloadGap) {
      reloading = true;
      const started = Date.now();
      run(async () => {
        try {
          await store.loadTracks(true);
        } finally {
          lastReload = Date.now();
          reloadGap = Math.max(4000, (lastReload - started) * 10);
          reloading = false;
        }
      });
    }
  });
  await listen<ScanFinished>("scan-finished", (e) => {
    setStatus("");
    const { addedOrUpdated, removed, errors, inboxed, unreachable } = e.payload;
    const parts: string[] = [];
    if (addedOrUpdated || removed) {
      parts.push(
        `Library updated: ${addedOrUpdated} added or changed, ${removed} removed${errors ? `, ${errors} unreadable` : ""}.` +
          (inboxed ? ` ${inboxed} new in Inbox.` : ""),
      );
    }
    // A drive that isn't plugged in: its music stays in the library until it's back.
    if (unreachable.length) {
      parts.push(
        unreachable.length === 1
          ? `Couldn't reach ${unreachable[0]}; its tracks were kept.`
          : `Couldn't reach ${unreachable.length} folders; their tracks were kept.`,
      );
    }
    if (parts.length) toast(parts.join(" "));
    // Watched folders rescan often; a scan that found nothing leaves the screen alone.
    if (addedOrUpdated || removed || inboxed) run(() => store.loadTracks(true));
  });
  await listen<string>("scan-error", (e) => {
    setStatus("");
    toast(`Scan failed: ${e.payload}`, true);
  });

  await listen("library-changed", () => run(() => Promise.all([store.loadRemote(), store.loadPlaylists(), store.loadTracks(true)])));
  await listen("remote-states", () => run(() => store.loadRemote()));
  await listen<ServerSync>("server-sync", (e) => {
    const { songs, done, error, quiet } = e.payload;
    if (done && !error) run(tellMissing);
    if (quiet) return;
    setStatus(done ? "" : `Syncing server… ${songs.toLocaleString()} songs`);
    if (error) toast(`Server sync failed: ${error}`, true);
  });
  await listen<string[]>("server-refused", (e) => {
    const msgs = e.payload;
    if (!msgs.length) return;
    const more = msgs.length > 1 ? ` (and ${msgs.length - 1} more)` : "";
    toast(`${msgs[0]}${more}`, true);
  });

  await store.loadPlaylists();
  await store.loadRemote();
  await store.loadTracks();
  const loaded = performance.now();
  await api.cmd("emit");
  mountRemoteQueueFocus();
  void checkRemoteQueue();
  run(tellMissing);
  await loadPlugins();
  void api.uiReady(store.tracks.size, pluginFailures());
  if (await perfEnabled()) void runBenchmark(mainStart, loaded);

  // Pick up files changed while the app was closed.
  const folders = await api.getFolders();
  if (folders.length) api.rescan();
  if (needsSetup()) void openSetup();
  else if (!folders.length && store.tracks.size === 0) openSettings();
  else offerNewYear();
  mountFireworks();

  window.addEventListener("keydown", (e) => {
    const target = e.target as HTMLElement;
    const typing = target.tagName === "INPUT" || target.tagName === "TEXTAREA" || target.tagName === "SELECT";
    if (modKey(e) && e.key.toLowerCase() === "f") {
      e.preventDefault();
      if (mode() === "listening") listening.focusSearch();
      else ($("#search") as HTMLInputElement).focus();
      return;
    }
    if (modKey(e) && e.key.toLowerCase() === "l" && !document.querySelector(".backdrop")) {
      e.preventDefault();
      run(toggleMode);
      return;
    }
    if (modKey(e) && e.key === ",") {
      e.preventDefault();
      openSettings();
      return;
    }
    if (typing || document.querySelector(".backdrop")) return;
    if (e.key === " ") {
      e.preventDefault();
      run(playPause);
    } else if (modKey(e) && e.key === "ArrowRight") {
      run(() => api.cmd("next"));
    } else if (modKey(e) && e.key === "ArrowLeft") {
      run(() => api.cmd("prev"));
    }
  });

  // Disable the webview's default context menu outside our own menus.
  window.addEventListener("contextmenu", (e) => {
    const t = e.target as HTMLElement;
    if (!(t.tagName === "INPUT" || t.tagName === "TEXTAREA")) e.preventDefault();
  });
}

main().catch((e) => toast(String(e), true));
