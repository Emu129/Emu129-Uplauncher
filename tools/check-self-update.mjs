// Essai réel de la mise à jour automatique, sur le système qui exécute ce script (lancé par la CI) :
//  1. construit deux versions, 0.0.1 et 0.0.2, avec une clé de test et une adresse locale ;
//  2. installe la 0.0.1 comme un joueur ;
//  3. lui propose une 0.0.2 signée par une autre clé : elle doit la refuser et rester en 0.0.1 ;
//  4. lui propose la vraie 0.0.2 : elle doit s'installer, se relancer et se dire à jour.
//
//   node tools/check-self-update.mjs
//
// Remplace l'Uplauncher installé sur cette machine : à lancer en CI ou sur une machine de développement.
import { execFileSync, spawn } from "node:child_process";
import { chmodSync, cpSync, createReadStream, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, statSync }
  from "node:fs";
import { createServer } from "node:http";
import { homedir, tmpdir } from "node:os";
import { basename, join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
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
    plugins: { updater: { pubkey: key.publicKey, endpoints: [`http://127.0.0.1:${PORT}/latest.json`],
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

function stopAll() {
  try {
    if (platform === "win32") execFileSync("taskkill", ["/F", "/IM", "Alaxar.exe"], { stdio: "ignore" });
    else execFileSync("pkill", ["-x", "Alaxar"], { stdio: "ignore" });
  } catch {
    // déjà fermé
  }
}

const readLog = () => (existsSync(logFile) ? readFileSync(logFile, "utf8") : "");

/** Lance le programme et attend chaque texte du journal, dans l'ordre. */
async function launchAndExpect(program, expected, seconds) {
  rmSync(logFile, { force: true });
  spawn(program, [], { detached: true, stdio: "ignore" }).unref();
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
    response.writeHead(404).end();
  }
});

let failure = null;
try {
  await new Promise((resolve) => server.listen(PORT, "127.0.0.1", resolve));
  stopAll();
  const program = install(oldVersion);

  console.log("\n== Update signed with another key");
  const copy = join(work, updatePackage);
  cpSync(join(newVersion, updatePackage), copy);
  tauri(["signer", "sign", "-f", otherKey.path, "-p", "", "--app-version", NEW, copy]);
  signature = readFileSync(`${copy}.sig`, "utf8");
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
  if (process.env.SCREENSHOT) {
    await sleep(8000);
    if (platform === "darwin") execFileSync("screencapture", ["-x", process.env.SCREENSHOT]);
    if (platform === "linux") execFileSync("import", ["-window", "root", process.env.SCREENSHOT]);
  }
  console.log("Self-update works");
} catch (error) {
  failure = error;
  console.error(error, `\nLog:\n${readLog()}`);
} finally {
  stopAll();
  server.close();
  server.closeAllConnections();
}
process.exit(failure ? 1 : 0);
