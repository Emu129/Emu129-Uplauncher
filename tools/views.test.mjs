import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { gameView, size, updateView } from "../ui/views.js";

const notInstalled = (available) =>
  ({ step: "notInstalled", directory: "/games", space: { download: 550e6, needed: 800e6, available } });

test("sizes are readable", () => {
  assert.equal(size(0), "0 Mo");
  assert.equal(size(549_900_000), "549 Mo");
  assert.equal(size(1_540_000_000), "1,5 Go");
});

test("the player sees the size and the folder before installing", () => {
  const view = gameView(notInstalled(20e9));
  assert.match(view.details, /550 Mo à télécharger, 800 Mo sur le disque \(20,0 Go disponibles\)/);
  assert.equal(view.directory, "/games");
  assert.deepEqual(view.buttons, ["install", "choose"]);
});

test("installing is not offered without enough space", () => {
  const view = gameView(notInstalled(100e6));
  assert.deepEqual(view.buttons, ["retry", "choose"]);
  assert.match(view.details, /Il faut 800 Mo, il reste 100 Mo/);
});

test("progress is a percentage", () => {
  assert.equal(gameView({ step: "installing", progress: { done: 1, total: 3 } }).progress, 33);
  assert.equal(gameView({ step: "installing", progress: { done: 0, total: 0 } }).progress, 100);
  assert.equal(updateView({ step: "downloading", version: "1.2.3", percent: 40 }).progress, 40);
});

const installed = { step: "installed", version: "1.0.3", directory: "/games", problem: null, player: "ruffle", hasFlash: true };
const closed = { windows: 0, problem: null };
const loggedOut = { step: "loggedOut", username: null, problem: null, autheliaLabel: null };
const loggedIn = { ...loggedOut, step: "loggedIn", username: "Player" };

test("the player logs in, then plays", () => {
  const view = gameView(installed, closed, loggedOut);
  assert.equal(view.login, true);
  assert.deepEqual(view.buttons, ["offline", "repair"]);
  assert.deepEqual(gameView(installed, closed, { ...loggedOut, autheliaLabel: "Authelia" }).buttons,
    ["authelia", "offline", "repair"]);
  assert.deepEqual(gameView(installed, closed, { ...loggedOut, step: "waitingForBrowser" }).buttons, ["cancel"]);
  const ready = gameView(installed, closed, loggedIn);
  assert.match(ready.title, /Player/);
  assert.equal(ready.login, false);
  assert.deepEqual(ready.buttons, ["play", "logout", "repair"]);
});

test("a second window can be opened, but not a repair", () => {
  assert.deepEqual(gameView(installed, { windows: 1, problem: null }, loggedIn).buttons, ["another", "logout"]);
  assert.match(gameView(installed, { windows: 2, problem: null }, loggedIn).title, /^2 fenêtres/);
});

test("the player can be changed when the game is closed", () => {
  assert.equal(gameView({ ...installed, player: "flash" }, closed, loggedIn).player, "flash");
  assert.equal(gameView(installed, { windows: 1, problem: null }, loggedIn).player, undefined);
  assert.equal(gameView({ ...installed, hasFlash: false }, closed, loggedIn).player, undefined);
});

/** Valeurs d'une énumération Rust, telles que la page les reçoit. */
function variants(file, name) {
  const source = readFileSync(join(import.meta.dirname, "../src-tauri/src", file), "utf8");
  const [, body] = new RegExp(`pub enum ${name} \\{([^}]+)\\}`).exec(source);
  return [...body.matchAll(/^    (\w+),$/gm)].map(([, variant]) => variant[0].toLowerCase() + variant.slice(1));
}

test("every play and login problem has a message", () => {
  const plays = variants("game/play.rs", "PlayProblem");
  const logins = variants("account.rs", "LoginProblem");
  assert.equal(plays.length, 4);
  assert.equal(logins.length, 8);
  const usual = gameView(installed, closed, loggedOut).title;
  for (const problem of plays) assert.notEqual(gameView(installed, { windows: 0, problem }, loggedOut).title, usual);
  for (const problem of logins) assert.notEqual(gameView(installed, closed, { ...loggedOut, problem }).title, usual);
});

test("every error of the program has a message", () => {
  const source = readFileSync(join(import.meta.dirname, "../src-tauri/src/game/error.rs"), "utf8");
  const codes = [...source.matchAll(/Self::\w+(?:\(_\)| \{ \.\. \})? => "(\w+)"/g)].map((match) => match[1]);
  assert.equal(codes.length, 8);
  for (const reason of codes) {
    assert.ok(gameView({ step: "failed", reason, directory: "/games" }).title, reason);
    const kept = gameView({ step: "installed", version: "1.0.3", directory: "/games", problem: reason });
    assert.match(kept.details, /pas mis à jour/, reason);
  }
});
