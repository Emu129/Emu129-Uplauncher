// Essai jetable : le lecteur Flash d'Adobe, à travers le relais, avec les paramètres de connexion.
import { execFileSync, spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, writeFileSync, existsSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
const site = "https://dofus.rawz06.fr/game/";
const adobe = "https://raw.githubusercontent.com/Grubsic/Adobe-Flash-Player-Debug-Downloads-Archive/9de2f9d1afaacd0f553c057495edbc59e94a54a0/";
const win = process.platform === "win32";
const work = join(homedir(), "flash probe é");
mkdirSync(work, { recursive: true });
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const fetchTo = (url, file) => execFileSync("curl", ["-fsSL", "--retry", "3", "-o", join(work, file), url]);
const manifest = await (await fetch(site + "manifest.json")).json();
const platform = win ? "windows-x86_64" : `darwin-${process.arch === "arm64" ? "aarch64" : "x86_64"}`;
fetchTo(site + "client.tar", "client.tar");
fetchTo(site + manifest.platforms[platform].relay.url, "relay.tar.gz");
for (const dir of ["client", "relay"]) mkdirSync(join(work, dir), { recursive: true });
execFileSync("tar", ["-xf", "client.tar", "-C", "client"], { cwd: work });
execFileSync("tar", ["-xzf", "relay.tar.gz", "-C", "relay"], { cwd: work });
fetchTo(site + "config.xml", "client/config.xml");
const [player, sum] = win ? ["Windows/flashplayer_32_sa.exe", "a4b333ac1da12026989549015303d82231982838bccfb544ba5fd188746066f0"]
  : ["Macintosh/flashplayer_32_sa.dmg", "236ecef54a7d6c3eed739c74b7e14946b07b6156cbcedda3bbbf444f1d17023a"];
const file = win ? "player.exe" : "player.dmg";
fetchTo(adobe + player, file);
if (createHash("sha256").update(readFileSync(join(work, file))).digest("hex") !== sum) throw new Error("bad player");
const trust = win ? join(process.env.APPDATA, "Macromedia", "Flash Player", "#Security", "FlashPlayerTrust")
  : join(homedir(), "Library/Preferences/Macromedia/Flash Player/#Security/FlashPlayerTrust");
mkdirSync(trust, { recursive: true });
writeFileSync(join(trust, "alaxar.cfg"), join(work, "client") + "\n");
const relay = spawn(join(work, "relay", "bin", win ? "java.exe" : "java"), ["-m", "relay/relay.Relay", "https://dofus.rawz06.fr", "--serve"], { stdio: ["pipe", "inherit", "inherit"] });
await sleep(6000);
const url = pathToFileURL(join(work, "client", "loader.swf")).href + "?htmlLogin=nobody&htmlPassword=~bad&htmlConfiguration=Perso&htmlServer=En%20ligne";
let app;
if (!win) {
  const out = execFileSync("hdiutil", ["attach", "-nobrowse", "-readonly", join(work, file)], { encoding: "utf8" });
  console.log(out);
  const volume = out.match(/\/Volumes\/.*/)[0].trim();
  execFileSync("cp", ["-R", join(volume, "Flash Player.app"), work]);
  app = join(work, "Flash Player.app");
}
const attempts = win ? { direct: [join(work, file), [url]] } : {
  direct: [join(app, "Contents/MacOS/Flash Player"), [url]],
  open: ["open", ["-n", "-W", "-a", app, url]],
};
for (const [name, [program, args]] of Object.entries(attempts)) {
  const child = spawn(program, args, { cwd: join(work, "client"), stdio: "inherit" });
  child.on("error", (e) => console.log(name, e.message));
  child.on("exit", (code, signal) => console.log(name, "exit", code, signal));
  await sleep(45000);
  const shot = join(tmpdir(), `${name}.jpg`);
  if (win) execFileSync("powershell", ["-NoProfile", "-Command", `Add-Type -AssemblyName System.Windows.Forms, System.Drawing
    $a=[System.Windows.Forms.Screen]::PrimaryScreen.Bounds; $i=New-Object System.Drawing.Bitmap $a.Width,$a.Height
    [System.Drawing.Graphics]::FromImage($i).CopyFromScreen($a.Location,[System.Drawing.Point]::Empty,$a.Size); $i.Save('${shot}',[System.Drawing.Imaging.ImageFormat]::Jpeg)`]);
  else { execFileSync("screencapture", ["-x", "-t", "jpg", shot]); execFileSync("sips", ["-Z", "1000", shot]); }
  if (existsSync(shot)) console.log(`Screen ${name}: ${readFileSync(shot).toString("base64")}`);
  child.kill();
  if (!win) try { execFileSync("pkill", ["-f", "Flash Player"]); } catch {}
  await sleep(3000);
}
relay.stdin.end();
process.exit(0);
