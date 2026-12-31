import { store } from "../store";
import { h, toast } from "../util";
import { run } from "./actions";
import { button } from "./dialogs";
import { setSetting } from "./settings";

/** Offers the New Year theme once, from New Year's Eve until 14 January. */
export function offerNewYear() {
  const today = new Date().toLocaleDateString("sv"); // 2026-12-31, in local time
  if (today < "2026-12-31" || today > "2027-01-14" || store.settings.newYear || store.settings.theme === "newyear") return;
  const answer = (yes: boolean) =>
    run(async () => {
      card.remove();
      await setSetting("newYear", "2027");
      if (!yes) return;
      await setSetting("theme", "newyear");
      toast("You can switch back in Settings → Appearance.");
    });
  const card = h(
    "div",
    { id: "gift" },
    h("strong", {}, "Happy New Year!"),
    h("p", {}, "Here's a small gift: a New Year theme."),
    h("div", { class: "row" }, button("Try it", () => answer(true), true), button("No thanks", () => answer(false))),
  );
  document.body.append(card);
}
