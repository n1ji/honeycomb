import { api, RemoteQueue, Track } from "../api";
import { store } from "../store";
import { h } from "../util";
import { run } from "./actions";
import { canOfferRemoteQueue, formatQueueOfferMeta, queueRemaining, shouldRefetchOnFocus } from "./queueofferlib";

let fetchGen = 0;
let continuing = false;

function canAsk(): boolean {
  return canOfferRemoteQueue({
    queueSync: store.settings.queueSync,
    serverCount: store.servers.length,
    queueLen: store.queue.trackIds.length,
    playingTrackId: store.tick.trackId,
  });
}

/** Ask each server for a saved play queue, while Honeycomb's own queue is empty. */
export async function checkRemoteQueue() {
  if (!canAsk()) {
    if (store.settings.queueSync === "off" && store.remoteQueue) store.setRemoteQueue(null);
    return;
  }
  const gen = ++fetchGen;
  try {
    const q = await api.remoteQueue();
    if (gen !== fetchGen || !canAsk()) return;
    if (!q || !queueOfferTrack(q)) {
      store.setRemoteQueue(null);
      return;
    }
    store.setRemoteQueue(q);
  } catch {
    // Unreachable servers stay quiet; the next focus or start tries again.
  }
}

/** Re-check servers when the window gets focus again after at least 5 minutes away. */
export function mountRemoteQueueFocus() {
  let blurredAt: number | null = document.hasFocus() ? null : Date.now();
  const onAway = () => {
    if (blurredAt === null) blurredAt = Date.now();
  };
  const onReturn = () => {
    const away = blurredAt;
    blurredAt = null;
    if (shouldRefetchOnFocus(away, Date.now())) void checkRemoteQueue();
  };
  window.addEventListener("blur", onAway);
  window.addEventListener("focus", onReturn);
  document.addEventListener("visibilitychange", () => {
    if (document.hidden) onAway();
    else onReturn();
  });
  store.on("queue", () => {
    if (store.queue.trackIds.length > 0 || store.queue.current !== null) fetchGen++;
  });
  store.on("settings", () => {
    if (store.settings.queueSync === "off" && store.remoteQueue) store.setRemoteQueue(null);
  });
  store.on("tracks", () => {
    const q = store.remoteQueue;
    if (q && (!store.servers.some((s) => s.id === q.sourceId) || !queueOfferTrack(q))) {
      store.setRemoteQueue(null);
    }
  });
}

export async function continueRemoteQueue() {
  const q = store.remoteQueue;
  if (!q || continuing) return;
  continuing = true;
  try {
    await api.load(q.trackIds, q.current, q.position);
    store.setRemoteQueue(null);
  } finally {
    continuing = false;
  }
}

export function queueOfferTrack(q: RemoteQueue): Track | undefined {
  const id = q.trackIds[q.current];
  return id === undefined ? undefined : store.tracks.get(id);
}

export function queueOfferMeta(q: RemoteQueue): string {
  return formatQueueOfferMeta(queueRemaining(q.trackIds.length, q.current), q.position);
}

export function renderQueueOffer(q: RemoteQueue, compact = false): HTMLElement | null {
  const t = queueOfferTrack(q);
  if (!t) return null;
  const meta = queueOfferMeta(q);
  const btn = h(
    "button",
    {
      type: "button",
      class: "btn primary queue-offer-btn",
      onclick: () => {
        btn.disabled = true;
        void run(continueRemoteQueue).finally(() => {
          btn.disabled = false;
        });
      },
    },
    "Continue",
  );
  return h(
    "div",
    { class: `queue-offer${compact ? " compact" : ""}` },
    h("div", { class: "queue-offer-kicker muted" }, q.sourceName || "Saved queue"),
    h("div", { class: "queue-offer-title", title: t.title }, t.title || "Unknown title"),
    t.artist ? h("div", { class: "queue-offer-artist muted", title: t.artist }, t.artist) : null,
    meta ? h("div", { class: "queue-offer-meta muted" }, meta) : null,
    h("div", { class: "queue-offer-actions" }, btn),
  );
}
