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

test("an installed game can be played and repaired", () => {
  const status = { step: "installed", version: "1.0.3", directory: "/games", problem: null };
  assert.deepEqual(gameView(status).buttons, ["play", "repair"]);
  assert.deepEqual(gameView({ ...status, problem: "network" }).buttons, ["play", "retry", "repair"]);
  assert.deepEqual(gameView(status, { windows: 1, problem: null }).buttons, ["another"]);
  assert.match(gameView(status, { windows: 2, problem: null }).title, /^2 fenêtres/);
});

test("every play problem has a message", () => {
  const source = readFileSync(join(import.meta.dirname, "../src-tauri/src/game/play.rs"), "utf8");
  const [, variants] = /pub enum PlayProblem \{([^}]+)\}/.exec(source);
  const names = [...variants.matchAll(/^    (\w+),$/gm)].map(([, name]) => name[0].toLowerCase() + name.slice(1));
  assert.equal(names.length, 3);
  const status = { step: "installed", version: "1.0.3", directory: "/games", problem: null };
  for (const problem of names) {
    assert.doesNotMatch(gameView(status, { windows: 0, problem }).title, /prêt/, problem);
  }
});

test("every error of the program has a message", () => {
  const source = readFileSync(join(import.meta.dirname, "../src-tauri/src/game/error.rs"), "utf8");
  const codes = [...source.matchAll(/Self::\w+(?:\(_\)| \{ \.\. \})? => "(\w+)"/g)].map((match) => match[1]);
  assert.equal(codes.length, 8);
  for (const reason of codes) {
    assert.ok(gameView({ step: "failed", reason, directory: "/games" }).title, reason);
    const kept = gameView({ step: "installed", version: "1.0.3", directory: "/games", problem: reason });
    assert.match(kept.title, /pas mis à jour/, reason);
  }
});
