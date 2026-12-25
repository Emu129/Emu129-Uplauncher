// Affiche ce que fait le programme : sa propre mise à jour (src-tauri/src/self_update.rs), puis l'installation du jeu
// (src-tauri/src/game/mod.rs). La page ne décide de rien, elle montre l'état reçu et transmet les clics.
import { gameView, updateView } from "./views.js";

const { core, event } = window.__TAURI__;
const element = (id) => document.getElementById(id);

function show(view) {
  element("status").textContent = view.title;
  element("details").textContent = view.details ?? "";
  element("folder").hidden = !view.directory;
  element("directory").textContent = view.directory ?? "";
  const progress = element("progress");
  progress.hidden = view.progress === undefined;
  if (typeof view.progress === "number") progress.value = view.progress;
  else progress.removeAttribute("value");
  for (const id of ["play", "another", "install", "retry", "repair", "choose"]) element(id).hidden = !view.buttons?.includes(id);
}

let update = { step: "checking" };
let game = { step: "waiting" };
let play = { windows: 0, problem: null };

function refresh() {
  element("update-failed").hidden = update.step !== "failed";
  show(game.step === "waiting" ? updateView(update) : gameView(game, play));
}

/** Suit un état du programme : ses événements, et sa valeur actuelle, car la page a pu manquer les premiers. */
async function follow(name, read, apply) {
  let received = false;
  await event.listen(name, ({ payload }) => {
    received = true;
    apply(payload);
    refresh();
  });
  const current = await read();
  if (!received) apply(current);
  refresh();
}

const COMMANDS = {
  play: "play",
  another: "play",
  install: "install_game",
  retry: "retry_game",
  repair: "repair_game",
  choose: "choose_directory",
  logs: "open_logs",
};
for (const [id, command] of Object.entries(COMMANDS)) {
  element(id).addEventListener("click", () => core.invoke(command));
}

await follow("play-status", () => core.invoke("play_status"), (status) => { play = status; });
await follow("game-status", () => core.invoke("game_status"), (status) => { game = status; });
await follow("update-status", async () => {
  const snapshot = await core.invoke("update_status");
  element("version").textContent = snapshot.version;
  return snapshot.status;
}, (status) => { update = status; });
