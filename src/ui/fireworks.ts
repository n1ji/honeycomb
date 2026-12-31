import art from "../newyear.svg?raw";
import { store } from "../store";

/** The New Year theme's fireworks go off once and settle into its still picture. */
export function fireworks() {
  document.getElementById("fireworks")?.remove();
  if (store.settings.theme !== "newyear" || matchMedia("(prefers-reduced-motion: reduce)").matches) return;
  const svg = new DOMParser().parseFromString(art, "image/svg+xml").documentElement;
  svg.id = "fireworks";
  svg.lastElementChild!.lastElementChild!.addEventListener("animationend", () => svg.remove());
  document.body.append(svg);
}

/** Now, and again at midnight on New Year's Eve if Honeycomb is still open. */
export function mountFireworks() {
  fireworks();
  const now = new Date();
  const left = new Date(now.getFullYear() + 1, 0, 1).getTime() - now.getTime();
  // A timer longer than this would go off right away.
  if (left < 2 ** 31) window.setTimeout(fireworks, left);
}
