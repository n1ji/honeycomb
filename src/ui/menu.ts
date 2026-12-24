import { h } from "../util";
import { positionSubmenu, SUBMENU_MARGIN } from "./menulib";

export interface MenuItem {
  label: string;
  action?: () => void;
  submenu?: MenuItem[];
  disabled?: boolean;
  separator?: boolean;
}

export const SEP: MenuItem = { label: "", separator: true };

let current: HTMLElement | null = null;

export function closeMenu() {
  current?.remove();
  current = null;
}

window.addEventListener("mousedown", (e) => {
  if (current && !current.contains(e.target as Node)) closeMenu();
});
window.addEventListener("blur", closeMenu);
document.addEventListener("dialog-open", closeMenu);
window.addEventListener("keydown", (e) => {
  if (e.key === "Escape") closeMenu();
});

function build(items: MenuItem[]): HTMLElement {
  const el = h("div", { class: "menu" });
  for (const it of items) {
    if (it.separator) {
      el.append(h("div", { class: "menu-sep" }));
      continue;
    }
    const label = h("span", { class: "menu-label" }, it.label);
    const row = h("div", { class: `menu-item${it.disabled ? " disabled" : ""}${it.submenu ? " has-sub" : ""}` }, label);
    row.addEventListener("mouseenter", () => {
      if (label.scrollWidth > label.clientWidth) label.title = it.label;
      else label.removeAttribute("title");
    });
    if (it.submenu) {
      const sub = build(it.submenu);
      sub.classList.add("submenu");
      row.append(sub);
      row.addEventListener("mouseenter", () => {
        const hidden = sub.offsetWidth === 0;
        if (hidden) sub.style.display = "block";
        const width = sub.offsetWidth;
        const height = sub.offsetHeight;
        if (hidden) sub.style.display = "";
        const pos = positionSubmenu(
          row.getBoundingClientRect(),
          { width, height },
          { width: window.innerWidth, height: window.innerHeight },
        );
        if (pos.clampedX) {
          sub.style.left = `${pos.left}px`;
          sub.style.right = "auto";
        } else {
          sub.style.left = pos.flipped ? "auto" : "100%";
          sub.style.right = pos.flipped ? "100%" : "auto";
        }
        sub.style.top = `${pos.top}px`;
        sub.style.transformOrigin = pos.flipped ? "top right" : "top left";
      });
    } else if (!it.disabled && it.action) {
      const action = it.action;
      row.addEventListener("click", () => {
        closeMenu();
        action();
      });
    }
    el.append(row);
  }
  return el;
}

export function openMenu(x: number, y: number, items: MenuItem[]) {
  closeMenu();
  const el = build(items);
  document.body.append(el);
  const width = el.offsetWidth;
  const height = el.offsetHeight;
  el.style.left = `${Math.max(SUBMENU_MARGIN, Math.min(x, window.innerWidth - width - SUBMENU_MARGIN))}px`;
  el.style.top = `${Math.max(SUBMENU_MARGIN, Math.min(y, window.innerHeight - height - SUBMENU_MARGIN))}px`;
  current = el;
}
