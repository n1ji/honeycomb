// Servers (Navidrome and other OpenSubsonic servers) in Settings → Library:
// their rows next to the folders, adding one, and how they stream.
import { listen } from "@tauri-apps/api/event";
import { ask, message, open } from "@tauri-apps/plugin-dialog";
import { api, Server, ServerSync } from "../api";
import { store } from "../store";
import { fmtDate, h, toast } from "../util";
import { run } from "./actions";
import { button, modal } from "./dialogs";
import { checkRemoteQueue } from "./queueoffer";

/** Rows for the Settings → Library list; `refresh` redraws the list. */
export async function serverRows(refresh: () => Promise<void>): Promise<HTMLElement[]> {
  const servers = await api.servers();
  return servers.map((s) => {
    const info = [
      `${s.tracks.toLocaleString()} songs`,
      s.pinned ? `${s.pinned.toLocaleString()} offline` : "",
      s.lastSync ? `synced ${fmtDate(s.lastSync)}` : "not synced yet",
      s.waiting ? `${s.waiting} changes waiting to be sent` : "",
    ].filter(Boolean);
    const lines = [h("span", { title: s.url }, `${s.name} · ${s.url}`), h("span", { class: "muted server-info" }, `${info.join(" · ")} · keeps your ratings, plays and playlists`)];
    if (s.error) lines.push(h("span", { class: "server-error" }, s.error));
    if (s.missing) {
      const missing = s.missing.toLocaleString();
      const remove = async () => {
        const ok = await ask(
          `Remove ${missing} songs from your library? Their listening history and places in your playlists go too, and that can't be undone. Nothing changes on the server.`,
          { title: "Remove missing songs", kind: "warning", okLabel: "Remove them", cancelLabel: "Keep them" },
        );
        if (ok) await sync(s, refresh, s.missing);
      };
      lines.push(
        h(
          "span",
          { class: "server-error" },
          `The server no longer lists ${missing} of these songs. It may still be scanning, or one of its drives isn't connected, so Honeycomb kept them. Removed them yourself?`,
        ),
        button("Remove them here too…", () => run(remove)),
      );
    }
    if (scrobblingOn()) {
      lines.push(
        h(
          "span",
          { class: "muted server-info" },
          "Honeycomb's scrobbling plugin is on. If this server also scrobbles to Last.fm, plays count twice: turn one of them off.",
        ),
      );
    }
    return h(
      "li",
      { class: "server-row" },
      h("div", { class: "server-lines" }, ...lines),
      h(
        "div",
        { class: "row" },
        s.error ? button("Sign in again…", () => openAddServer(() => run(refresh), s)) : null,
        button("Sync", () => run(() => sync(s, refresh))),
        button("Disconnect", () => run(async () => (await disconnect(s)) && (await refresh()))),
      ),
    );
  });
}

/** Sync, then redraw the rows. `agreed`: how many missing songs the user said can go. */
async function sync(s: Server, refresh: () => Promise<void>, agreed = 0) {
  let stop = () => {};
  stop = await listen<ServerSync>("server-sync", (e) => {
    if (e.payload.id !== s.id || !e.payload.done) return;
    stop();
    run(refresh);
  });
  const started = await api.serverSync(s.id, agreed);
  toast(started ? `Syncing ${s.name}…` : `${s.name} is already syncing. Try again in a moment.`);
}

/** Servers whose missing songs were already mentioned. */
const told = new Set<number>();

/** Say it once when a sync just found that a server lost lots of songs. */
export async function tellMissing() {
  for (const s of await api.servers()) {
    if (!s.missing) told.delete(s.id);
    else if (!told.has(s.id) && Date.now() / 1000 - (s.lastSync ?? 0) < 60) {
      told.add(s.id);
      toast(`${s.name} no longer lists ${s.missing.toLocaleString()} of its songs. Honeycomb kept them: see Settings → Library.`, true);
    }
  }
}

function scrobblingOn(): boolean {
  try {
    return (JSON.parse(store.settings["plugins.enabled"] || "[]") as string[]).includes("scrobbling");
  } catch {
    return false;
  }
}

async function disconnect(s: Server): Promise<boolean> {
  const offline = s.pinned
    ? `\n\nYou have ${s.pinned.toLocaleString()} songs from it on this computer. Keep them as files in Music/Honeycomb (with their ratings and play counts), or delete them?`
    : "";
  if (!(await ask(`Disconnect from ${s.name}? Its songs leave your library; the music on the server isn't touched.${offline}`, { title: "Disconnect", kind: "warning", okLabel: "Disconnect" })))
    return false;
  let keep = true;
  if (s.pinned) {
    keep = await ask(`Keep the ${s.pinned.toLocaleString()} songs that are on this computer?`, {
      title: "Disconnect",
      okLabel: "Keep the music on this computer",
      cancelLabel: "Delete it",
    });
  }
  const r = await api.serverRemove(s.id, keep);
  toast(r.kept ? `Disconnected. ${r.kept} songs are kept in ${r.folder}.` : `Disconnected from ${s.name}.`);
  return true;
}

/** The "Add a server…" dialog; `onAdded` runs once one was added. `again`: sign in to this one again instead. */
export function openAddServer(onAdded: () => void, again?: Server) {
  const m = modal(again ? "Sign in again" : "Add a server");
  const field = (label: string, input: HTMLInputElement) => h("label", { class: "field" }, h("span", {}, label), input);
  const url = h("input", { class: "input", type: "text", placeholder: "music.example.com or 192.168.1.10:4533", value: again?.url, disabled: !!again });
  const user = h("input", { class: "input", type: "text", autocomplete: "username", value: again?.username, disabled: !!again });
  const pass = h("input", { class: "input", type: "password", autocomplete: "current-password" });
  let certPath = "";
  const certPass = h("input", { class: "input", type: "password", autocomplete: "off", placeholder: "Certificate password" });
  const certName = h("span", { class: "muted" }, "None");
  const certField = h("label", { class: "field" }, h("span", {}, "Client certificate (only if your server asks for one)"), h("div", { class: "row" }, button("Choose .p12…", () =>
    run(async () => {
      const f = await open({ multiple: false, title: "Choose a client certificate", filters: [{ name: "Certificate", extensions: ["p12", "pfx"] }] });
      if (typeof f !== "string") return;
      certPath = f;
      certName.textContent = f.split(/[\\/]/).pop() || f;
      certPass.hidden = false;
      certPass.focus();
    }),
  ), certName), certPass);
  certPass.hidden = true;
  const about = again
    ? "Your songs, ratings, plays and playlists stay as they are."
    : "Navidrome and other Subsonic or OpenSubsonic servers. Honeycomb mirrors the song list, streams the music and keeps nothing else unless you make it available offline.";
  const status = h("p", { class: "muted" }, `${about} The password goes in the system keychain.`);
  const add = button(
    again ? "Sign in" : "Add",
    () =>
      run(async () => {
        if (!url.value.trim()) return url.focus();
        add.disabled = true;
        status.textContent = "Connecting…";
        status.classList.remove("server-error");
        try {
          await api.serverAdd(url.value.trim(), user.value.trim(), pass.value, certPath, certPass.value);
          m.close();
          toast(again ? "Signed in. Syncing your library…" : "Server added. Syncing its library…");
          onAdded();
          if (!again && scrobblingOn()) {
            await message(
              "Honeycomb's scrobbling plugin is on. If this server also sends your plays to Last.fm or ListenBrainz, every song you play from it will be counted twice.\n\n" +
                "Pick one to do the scrobbling: turn it off in the server's settings, or turn off Honeycomb's plugin in Settings → Plugins.",
              { title: "Scrobbling twice?", kind: "warning", okLabel: "Got it" },
            );
          }
        } catch (e) {
          status.textContent = String(e);
          status.classList.add("server-error");
          add.disabled = false;
        }
      }),
    true,
  );
  pass.addEventListener("keydown", (e) => e.key === "Enter" && add.click());
  m.body.append(field("Address", url), field("Username", user), field("Password", pass), certField, status);
  m.footer.append(button("Cancel", () => m.close()), add);
  (again ? pass : url).focus();
}

/** How servers' music plays (`serverStream`), is kept offline (`serverOffline`) and syncs the queue (`queueSync`). */
export function serverQuality(setSetting: (k: string, v: string) => Promise<void>): HTMLElement[] {
  const pick = (key: string, title: string, note: string) => {
    const sel = h("select", { class: "input" });
    for (const [v, label] of [
      ["", "Original files (best, gapless)"],
      ["opus-320", "Opus 320 kbps"],
      ["opus-192", "Opus 192 kbps"],
      ["opus-128", "Opus 128 kbps"],
      ["mp3-192", "MP3 192 kbps"],
    ]) {
      sel.append(h("option", { value: v, selected: (store.settings[key] || "") === v }, label));
    }
    sel.addEventListener("change", () => run(() => setSetting(key, sel.value)));
    return h("label", { class: "field" }, h("span", {}, title), sel, h("span", { class: "muted" }, note));
  };
  const queueSync = h("input", { type: "checkbox", checked: store.settings.queueSync === "on" });
  queueSync.addEventListener("change", () =>
    run(async () => {
      await setSetting("queueSync", queueSync.checked ? "on" : "off");
      if (!queueSync.checked) store.setRemoteQueue(null);
      else void checkRemoteQueue();
    }),
  );
  return [
    pick("serverStream", "Stream from servers", "Lower quality saves data away from home. The server converts the music, so changes between songs may not be gapless."),
    pick("serverOffline", "Keep offline as", "For albums kept offline and server songs synced to a folder or device (unless the sync converts them itself). Smaller copies fit more music; the server does the converting, and copies made before stay as they are."),
    h("label", { class: "check" }, queueSync, "Remember my queue on my music server"),
    h("p", { class: "muted" }, "Saves your queue there and offers to continue one you left on another device. Each server keeps one queue per user, so other apps signed in as the same user can see and replace it."),
  ];
}
