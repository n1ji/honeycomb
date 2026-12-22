import { artUrl } from "../api";
import { store } from "../store";
import { h } from "../util";

/** A stable hue per name, for covers that have no artwork. */
function hue(name: string): number {
  let x = 7;
  for (let i = 0; i < name.length; i++) x = (x * 31 + name.charCodeAt(i)) >>> 0;
  return x % 360;
}

/** A square (or, for artists, hexagonal) cover; without artwork it shows the name's first letter on its own tint. */
export function cover(artId: number | null, name: string, lazy = true): HTMLElement {
  const box = h("div", { class: "ln-cover", "data-letter": (name.trim()[0] ?? "♫").toUpperCase() });
  box.style.setProperty("--tint", `hsl(${hue(name)} 42% 52%)`);
  if (artId !== null) {
    const img = h("img", { alt: "", decoding: "async", draggable: "false" });
    img.addEventListener("load", () => img.classList.add("ready"));
    img.addEventListener("error", () => img.remove());
    if (lazy) img.dataset.src = artUrl(artId);
    else {
      img.src = artUrl(artId);
      if (img.complete && img.naturalWidth) img.classList.add("ready", "instant");
    }
    box.append(img);
  }
  return box;
}

/** Summary of server offline state across an album's tracks, for marks and tile change checks. */
export function offlineState(ids: readonly number[]): "" | "down" | "kept" {
  if (!store.remote.size) return "";
  let kept = 0;
  let remote = 0;
  for (let i = 0; i < ids.length; i++) {
    const s = store.remote.get(ids[i]);
    if (!s) continue;
    remote++;
    if (s === "downloading") return "down";
    if (s !== "remote") kept++;
  }
  return remote && kept === remote ? "kept" : "";
}

/** ● when every server song of the album is kept on this computer, ↓ while it downloads. */
export function albumMark(ids: readonly number[]): HTMLElement | null {
  const state = offlineState(ids);
  if (state === "down") return h("span", { class: "offline-mark", title: "Downloading to this computer" }, "↓");
  if (state === "kept") return h("span", { class: "offline-mark", title: "On this computer" }, "●");
  return null;
}

export interface TileOptions {
  art: HTMLElement;
  title: string;
  sub: string | HTMLElement;
  tooltip?: string;
  cls?: string;
  mark?: HTMLElement | null;
  playing?: boolean;
  open?: () => void;
  play: () => void;
  menu?: (e: MouseEvent) => void;
  /** False inside listbox options, where keyboard focus stays on the grid via aria-activedescendant. */
  playFocusable?: boolean;
}

export function tile(o: TileOptions): HTMLElement {
  const subEl = typeof o.sub === "string" ? h("div", { class: "ln-tile-sub" }, o.sub) : o.sub;
  const el = h(
    "div",
    {
      class: `ln-tile${o.cls ? ` ${o.cls}` : ""}${o.playing ? " playing" : ""}`,
      title: o.tooltip ?? o.title,
      onclick: o.open,
    },
    o.art,
    h("div", { class: "ln-tile-title" }, o.mark, o.title),
    subEl,
  );
  const playFocusable = o.playFocusable !== false;
  const playBtn = h(
    "button",
    {
      class: "ln-tile-play",
      type: "button",
      title: "Play",
      tabindex: playFocusable ? undefined : -1,
      "aria-hidden": playFocusable ? undefined : "true",
      draggable: "false",
      onclick: (e: Event) => {
        e.stopPropagation();
        o.play();
      },
    },
    "▶",
  );
  if (!playFocusable) {
    playBtn.addEventListener("mousedown", (e) => e.stopPropagation());
    playBtn.addEventListener("dblclick", (e) => e.stopPropagation());
    playBtn.addEventListener("dragstart", (e) => e.preventDefault());
  }
  o.art.append(playBtn);
  if (o.menu) el.addEventListener("contextmenu", o.menu as EventListener);
  return el;
}
