// Fabrique latest.json, lu par l'Uplauncher installé pour savoir s'il existe une version plus récente.
//
//   node tools/update-manifest.mjs <version> <adresse des fichiers> <dossier des fichiers et de leurs .sig>
//
// Écrit latest.json dans ce dossier. Échoue si un des trois systèmes manque.
import { existsSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

const PACKAGES = [
  { pattern: /-setup\.exe$/, targets: ["windows-x86_64"] },
  { pattern: /\.app\.tar\.gz$/, targets: ["darwin-aarch64", "darwin-x86_64"] },
  { pattern: /\.AppImage$/, targets: ["linux-x86_64"] },
];

/** Numéro de la clé, dans une clé publique ou une signature minisign encodée par Tauri. */
export function keyId(encoded) {
  const line = Buffer.from(encoded, "base64").toString("utf8").split("\n")[1] ?? "";
  return Buffer.from(line, "base64").subarray(2, 10).toString("hex");
}

export function buildManifest({ version, baseUrl, files, readSignature, publicKey = null, packages = PACKAGES }) {
  const platforms = {};
  for (const { pattern, targets } of packages) {
    const found = files.filter((file) => pattern.test(file));
    if (found.length !== 1) throw new Error(`Expected one file for ${targets}, found ${found.length}`);
    const signature = readSignature(found[0]).trim();
    if (!signature) throw new Error(`Empty signature for ${found[0]}`);
    // Publiée avec une autre clé que celle des Uplaunchers installés, une version ne pourrait plus être remplacée.
    if (publicKey !== null && keyId(signature) !== keyId(publicKey)) {
      throw new Error(`${found[0]} is not signed with the key of tauri.conf.json`);
    }
    const url = `${baseUrl.replace(/\/$/, "")}/${encodeURIComponent(found[0])}`;
    for (const target of targets) platforms[target] = { signature, url };
  }
  return { version, pub_date: new Date().toISOString(), platforms };
}

/** Le paquet du système qui exécute ce script, pour les tests. */
export function currentPackage() {
  const target = { win32: "windows-x86_64", darwin: "darwin-aarch64", linux: "linux-x86_64" }[process.platform];
  return PACKAGES.filter(({ targets }) => targets.includes(target));
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? "").href) {
  const [version, baseUrl, directory] = process.argv.slice(2);
  if (!directory) {
    console.error("usage: update-manifest.mjs <version> <base url> <directory>");
    process.exit(2);
  }
  const config = JSON.parse(readFileSync(new URL("../src-tauri/tauri.conf.json", import.meta.url), "utf8"));
  const manifest = buildManifest({
    publicKey: config.plugins.updater.pubkey,
    version,
    baseUrl,
    files: readdirSync(directory),
    readSignature: (file) => {
      const path = join(directory, `${file}.sig`);
      if (!existsSync(path)) throw new Error(`Missing signature: ${path}`);
      return readFileSync(path, "utf8");
    },
  });
  writeFileSync(join(directory, "latest.json"), `${JSON.stringify(manifest, null, 2)}\n`);
}
