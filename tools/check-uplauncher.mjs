// Essai réel de la mise à jour automatique et de l'installation du jeu, sur le système qui exécute ce script (lancé par la CI) :
//  1. construit deux versions, 0.0.1 et 0.0.2, avec une clé de test et une adresse locale ;
//  2. installe la 0.0.1 comme un joueur ;
//  3. lui propose une 0.0.2 signée par une autre clé : elle doit la refuser et rester en 0.0.1 ;
//  4. lui propose la vraie 0.0.2 : elle doit s'installer, se relancer et se dire à jour ;
//  5. installe un petit jeu de test, en fermant l'Uplauncher au milieu : il doit reprendre et finir au lancement suivant ;
//  6. publie une nouvelle version de ce jeu, puis arrête le serveur : le jeu se met à jour, puis s'ouvre sans réseau.
//
//   node tools/check-uplauncher.mjs
//
// Avec REAL_GAME=true, il installe aussi le vrai jeu de production (557 Mo) et l'ouvre. À la demande seulement : c'est
// le serveur du jeu qui l'envoie.
//
// Remplace l'Uplauncher installé sur cette machine : à lancer en CI ou sur une machine de développement.
import { execFileSync, spawn } from "node:child_process";
import {
  chmodSync, cpSync, createReadStream, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, statSync,
  writeFileSync,
} from "node:fs";
import { createServer } from "node:http";
import { connect } from "node:net";
import { homedir, tmpdir } from "node:os";
import { basename, dirname, join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { mirrorGame } from "./real-game.mjs";
import { createTestGame } from "./test-game.mjs";
import { buildManifest, currentPackage } from "./update-manifest.mjs";

const OLD = "0.0.1";
const NEW = "0.0.2";
const PORT = 18555;
const root = join(import.meta.dirname, "..");
const work = mkdtempSync(join(tmpdir(), "uplauncher-"));
const platform = process.platform;
const tauriCli = join(root, "node_modules", "@tauri-apps", "cli", "tauri.js");
const bundles = { win32: "nsis", darwin: "app,dmg", linux: "appimage" }[platform];
const target = platform === "darwin" ? ["--target", "universal-apple-darwin"] : [];
const bundleDirectory = join(root, "src-tauri", "target", ...target.slice(1), "release", "bundle");
const logFile = {
  win32: join(process.env.LOCALAPPDATA ?? "", "org.emu129.uplauncher", "logs", "uplauncher.log"),
  darwin: join(homedir(), "Library", "Logs", "org.emu129.uplauncher", "uplauncher.log"),
  linux: join(process.env.XDG_DATA_HOME ?? join(homedir(), ".local", "share"), "org.emu129.uplauncher", "logs", "uplauncher.log"),
}[platform];
const settingsFile = {
  win32: join(process.env.APPDATA ?? "", "org.emu129.uplauncher", "settings.json"),
  darwin: join(homedir(), "Library", "Application Support", "org.emu129.uplauncher", "settings.json"),
  linux: join(process.env.XDG_CONFIG_HOME ?? join(homedir(), ".config"), "org.emu129.uplauncher", "settings.json"),
}[platform];

function tauri(args, env = {}) {
  execFileSync(process.execPath, [tauriCli, ...args], { cwd: root, stdio: "inherit", env: { ...process.env, ...env } });
}

function generateKey(name) {
  const path = join(work, name);
  tauri(["signer", "generate", "--ci", "-w", path, "-p", ""]);
  return { path, publicKey: readFileSync(`${path}.pub`, "utf8").trim() };
}

/** Construit une version et copie ses paquets à l'abri de la construction suivante. */
function build(version, key) {
  rmSync(bundleDirectory, { recursive: true, force: true });
  const config = {
    version,
    plugins: { game: { url: `http://127.0.0.1:${PORT}/game/` }, updater: { pubkey: key.publicKey, endpoints: [`http://127.0.0.1:${PORT}/latest.json`],
      dangerousInsecureTransportProtocol: true } },
  };
  tauri(["build", "--bundles", bundles, ...target, "--config", JSON.stringify(config)],
    { TAURI_SIGNING_PRIVATE_KEY: readFileSync(key.path, "utf8"), TAURI_SIGNING_PRIVATE_KEY_PASSWORD: "" });
  const output = join(work, version);
  mkdirSync(output);
  for (const kind of readdirSync(bundleDirectory)) {
    for (const file of readdirSync(join(bundleDirectory, kind))) {
      const path = join(bundleDirectory, kind, file);
      if (statSync(path).isFile()) cpSync(path, join(output, file));
    }
  }
  return output;
}

function packageOf(directory) {
  const [{ pattern }] = currentPackage();
  return readdirSync(directory).find((file) => pattern.test(file));
}

/** Installe une version comme un joueur et renvoie le programme à lancer. */
function install(directory) {
  if (platform === "win32") {
    execFileSync(join(directory, packageOf(directory)), ["/S"]);
    return join(process.env.LOCALAPPDATA, "Alaxar", "Alaxar.exe");
  }
  if (platform === "darwin") {
    const mount = join(work, "mount");
    const image = readdirSync(directory).find((file) => file.endsWith(".dmg"));
    execFileSync("hdiutil", ["attach", "-nobrowse", "-mountpoint", mount, join(directory, image)]);
    rmSync("/Applications/Alaxar.app", { recursive: true, force: true });
    execFileSync("cp", ["-R", join(mount, "Alaxar.app"), "/Applications/"]);
    execFileSync("hdiutil", ["detach", mount]);
    return "/Applications/Alaxar.app/Contents/MacOS/Alaxar";
  }
  const program = join(work, "Alaxar.AppImage");
  cpSync(join(directory, packageOf(directory)), program);
  chmodSync(program, 0o755);
  return program;
}

function kill(name) {
  try {
    if (platform === "win32") execFileSync("taskkill", ["/F", "/IM", `${name}.exe`], { stdio: "ignore" });
    else execFileSync("pkill", ["-9", "-x", name], { stdio: "ignore" });
  } catch {
    // déjà fermé
  }
}
const stopAll = () => kill("Alaxar");
const stopGame = () => {
  for (const name of [platform === "linux" ? "dofus" : "Dofus", platform === "darwin" ? "Flash Player" : "flashplayer"]) kill(name);
};

const isRelayOpen = () => new Promise((resolve) => {
  const socket = connect(14500, "127.0.0.1", () => { socket.destroy(); resolve(true); });
  socket.on("error", () => resolve(false));
});

async function waitForRelayToStop() {
  for (let i = 0; i < 20; i++) {
    if (!await isRelayOpen()) return;
    await sleep(500);
  }
  throw new Error("The relay is still running");
}

/** Écrit l'écran dans le journal de la CI, en JPEG et en base64. */
function printScreen(title) {
  const file = join(work, "screen.jpg");
  if (platform === "win32") {
    execFileSync("powershell", ["-NoProfile", "-Command", `
      Add-Type -AssemblyName System.Windows.Forms, System.Drawing
      $area = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
      $image = New-Object System.Drawing.Bitmap $area.Width, $area.Height
      [System.Drawing.Graphics]::FromImage($image).CopyFromScreen($area.Location, [System.Drawing.Point]::Empty, $area.Size)
      $image.Save("${file}", [System.Drawing.Imaging.ImageFormat]::Jpeg)`]);
  } else if (platform === "darwin") {
    execFileSync("screencapture", ["-x", "-t", "jpg", file]);
    execFileSync("sips", ["-Z", "1000", "-s", "formatOptions", "50", file], { stdio: "ignore" });
  } else {
    execFileSync("import", ["-window", "root", "-resize", "1000x", "-quality", "50", file]);
  }
  console.log(`Screen ${title}: ${readFileSync(file).toString("base64")}`);
}

function sign(file, signingKey, ...options) {
  tauri(["signer", "sign", "-f", signingKey.path, "-p", "", ...options, file]);
  return readFileSync(`${file}.sig`, "utf8");
}

const readLog = () => (existsSync(logFile) ? readFileSync(logFile, "utf8") : "");

/** Lance le programme et attend chaque texte du journal, dans l'ordre. */
async function launchAndExpect(program, expected, seconds, options = []) {
  rmSync(logFile, { force: true });
  spawn(program, options, { detached: true, stdio: "ignore" }).unref();
  await waitForLog(expected, seconds);
}

async function waitForLog(expected, seconds) {
  const deadline = Date.now() + seconds * 1000;
  const inOrder = () => expected.reduce((from, text) => {
    const at = from < 0 ? -1 : readLog().indexOf(text, from);
    return at < 0 ? -1 : at + text.length;
  }, 0) >= 0;
  while (!inOrder()) {
    if (Date.now() > deadline) throw new Error(`Not found in the log, in this order: ${expected.join(" / ")}`);
    await sleep(500);
  }
}

const key = generateKey("test.key");
const otherKey = generateKey("other.key");
const oldVersion = build(OLD, key);
const newVersion = build(NEW, key);
const updatePackage = packageOf(newVersion);
const createGame = (version) =>
  createTestGame({ version, directory: join(work, "published"), sign: (file) => sign(file, key) });
let game = createGame("1.0.7");
const gameDirectory = join(work, "game");
const isIn = (directory) => ([path, content]) => {
  const file = join(gameDirectory, directory, path);
  return existsSync(file) && readFileSync(file).equals(content);
};
const isInstalled = isIn("client");
const isPrepared = isIn(".alaxar/update/client");

let signature = "";
const server = createServer((request, response) => {
  const name = decodeURIComponent(basename(request.url));
  console.log(`${request.method} ${request.url}`);
  if (name === "latest.json") {
    response.setHeader("Content-Type", "application/json");
    response.end(JSON.stringify(buildManifest({ version: NEW, baseUrl: `http://127.0.0.1:${PORT}`,
      files: [updatePackage], readSignature: () => signature, packages: currentPackage() })));
  } else if (name === updatePackage) {
    response.setHeader("Content-Length", statSync(join(newVersion, name)).size);
    createReadStream(join(newVersion, name)).pipe(response);
  } else {
    game.respond(request, response);
  }
});

let failure = null;
try {
  await new Promise((resolve) => server.listen(PORT, "127.0.0.1", resolve));
  stopAll();
  rmSync(settingsFile, { force: true });
  const program = install(oldVersion);

  console.log("\n== Update signed with another key");
  const copy = join(work, updatePackage);
  cpSync(join(newVersion, updatePackage), copy);
  signature = sign(copy, otherKey, "--app-version", NEW);
  await launchAndExpect(program, [`Uplauncher ${OLD} started`, `Updating to ${NEW}`, "Update failed"], 90);
  console.log(readLog());
  if (readLog().includes(`Installing ${NEW}`)) throw new Error("An update with a wrong signature was installed");
  stopAll();
  await sleep(1000);

  console.log("\n== Update signed with our key");
  signature = readFileSync(join(newVersion, `${updatePackage}.sig`), "utf8");
  await launchAndExpect(program,
    [`Uplauncher ${OLD} started`, `Installing ${NEW}`, `Uplauncher ${NEW} started`, "Uplauncher up to date"], 180);
  console.log(readLog());
  stopAll();

  console.log("\n== Next launch");
  await launchAndExpect(program, [`Uplauncher ${NEW} started`, "Uplauncher up to date"], 60);
  // La page s'est chargée et a appelé le programme : la fenêtre n'est pas restée blanche.
  await waitForLog(["Window ready"], 30);
  // Le jeu n'est pas installé : l'Uplauncher le propose et ne télécharge rien sans l'accord du joueur.
  await waitForLog(["Game not installed"], 30);
  if (process.env.SCREENSHOT) {
    await sleep(8000);
    if (platform === "darwin") execFileSync("screencapture", ["-x", process.env.SCREENSHOT]);
    if (platform === "linux") execFileSync("import", ["-window", "root", process.env.SCREENSHOT]);
  }
  stopAll();
  await sleep(1000);

  console.log("\n== Game installation, interrupted");
  // Comme si le joueur avait choisi ce dossier et cliqué sur « Installer ».
  mkdirSync(join(gameDirectory, ".alaxar"), { recursive: true });
  mkdirSync(dirname(settingsFile), { recursive: true });
  writeFileSync(settingsFile, JSON.stringify({ gameDirectory }));
  game.stallArchiveAfter = 8_000_000;
  await launchAndExpect(program, ["Resuming the installation", `Installing the game ${game.version}`], 60);
  const deadline = Date.now() + 30_000;
  while (game.files.filter(isPrepared).length < 300) {
    if (Date.now() > deadline) throw new Error("The game files are not being installed");
    await sleep(500);
  }
  stopAll();
  await sleep(1000);
  if (game.files.some(isInstalled)) throw new Error("The installation was not interrupted");

  console.log("\n== Game installation, resumed");
  game.stallArchiveAfter = null;
  await launchAndExpect(program, ["Resuming the archive at byte", `Game ${game.version} ready`], 60);
  console.log(readLog());
  const [first, second] = game.archiveStarts;
  if (first !== 0 || !(second > 5_000_000)) throw new Error(`Archive requested from ${game.archiveStarts}`);
  if (!game.files.every(isInstalled)) throw new Error("Some game files are missing or damaged");
  for (const file of ["client/config.xml", "ruffle/dofus", "relay/bin/java"]) {
    if (!existsSync(join(gameDirectory, file))) throw new Error(`${file} is missing`);
  }
  stopAll();
  await sleep(1000);

  console.log("\n== Game update");
  const oldFiles = game.files.map(([path]) => path);
  game = createGame("1.0.8");
  await launchAndExpect(program, [`Installing the game ${game.version}: 1 files`, `Game ${game.version} ready`], 60);
  console.log(readLog());
  if (!game.files.every(isInstalled)) throw new Error("The game was not updated");
  if (game.archiveStarts.length > 0) throw new Error("The whole game was downloaded again");
  const removed = oldFiles.filter((path) => !game.files.some(([current]) => current === path));
  if (removed.length !== 1 || existsSync(join(gameDirectory, "client", removed[0]))) {
    throw new Error(`Old files were not removed: ${removed}`);
  }
  stopAll();
  await sleep(1000);

  if (process.env.REAL_GAME === "true") {
    console.log("\n== Real game");
    game = await mirrorGame({ directory: join(work, "published"), sign: (file) => sign(file, key) });
    const realDirectory = join(work, "real");
    mkdirSync(join(realDirectory, ".alaxar"), { recursive: true });
    writeFileSync(settingsFile, JSON.stringify({ gameDirectory: realDirectory }));
    await launchAndExpect(program, ["Relay ready", "Game window opened"], 900, ["--play"]);
    await sleep(60_000);
    printScreen("game");
    const gameLog = join(dirname(logFile), "game.log");
    console.log(readLog(), existsSync(gameLog) ? readFileSync(gameLog, "utf8").slice(0, 5000) : "");
    if (readLog().includes("Game window closed")) throw new Error("The game closed by itself");
    if (!await isRelayOpen()) throw new Error("The relay is not running");
    stopGame();
    await waitForLog(["Game window closed", "Relay stopped"], 20);
    await waitForRelayToStop();
    stopAll();
    await sleep(1000);
    // Même tué, l'Uplauncher ne laisse pas de relais derrière lui.
    await launchAndExpect(program, ["Relay ready", "Game window opened"], 60, ["--play"]);
    stopAll();
    await waitForRelayToStop();
    stopGame();
    // Le même jeu avec le lecteur Flash, téléchargé en plus.
    writeFileSync(settingsFile, JSON.stringify({ gameDirectory: realDirectory, player: "flash" }));
    await launchAndExpect(program, ["0 files and 1 components", "Game window opened"], 120, ["--play"]);
    await sleep(40_000);
    printScreen("flash");
    console.log(readLog());
    if (readLog().includes("Game window closed")) throw new Error("Flash closed by itself");
    if (platform === "darwin") execFileSync("codesign", ["--verify", "--strict", join(realDirectory, "flash", "Flash Player.app")]);
    stopGame();
    await waitForLog(["Game window closed", "Relay stopped"], 20);
    stopAll();
    writeFileSync(settingsFile, JSON.stringify({ gameDirectory }));
  }

  console.log("\n== Without network");
  server.close();
  server.closeAllConnections();
  await launchAndExpect(program, ["Update failed", "Game kept as it is", "Game 1.0.8 ready"], 60);
  console.log("Self-update, game installation and game update work");
} catch (error) {
  failure = error;
  console.error(error, `\nLog:\n${readLog()}`);
} finally {
  stopAll();
  stopGame();
  server.close();
  server.closeAllConnections();
}
process.exit(failure ? 1 : 0);
