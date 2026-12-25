// Petit jeu de test, publié comme le vrai (voir tools/game-manifest.mjs d'Emu129-client-ruffle) : même manifeste signé,
// même archive, mêmes adresses. Sert à check-uplauncher.mjs.
import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { gzipSync } from "node:zlib";

const BLOCK = 512;

function tarEntry(path, content) {
  const header = Buffer.alloc(BLOCK);
  const octal = (value, length) => `${value.toString(8).padStart(length - 1, "0")}\0`;
  header.write(path, 0);
  header.write(octal(0o755, 8), 100);
  header.write(octal(0, 8), 108);
  header.write(octal(0, 8), 116);
  header.write(octal(content.length, 12), 124);
  header.write(octal(0, 12), 136);
  header.write("        0", 148);
  header.write("ustar\x0000", 257);
  header.write(`${header.reduce((sum, byte) => sum + byte, 0).toString(8).padStart(6, "0")}\0 `, 148);
  return Buffer.concat([header, content, Buffer.alloc((BLOCK - (content.length % BLOCK)) % BLOCK)]);
}

const tar = (entries) => Buffer.concat([...entries, Buffer.alloc(2 * BLOCK)]);

/**
 * @param sign signe un fichier et renvoie le contenu de sa signature
 * @returns les fichiers du jeu et `respond(request, response)`, qui les sert sous /game/ et /client/
 */
export function createTestGame({ version, directory, sign }) {
  // D'une version à l'autre, seul le dernier fichier change, de nom et de contenu.
  const files = Array.from({ length: 1000 }, (_, i) =>
    [`data/file ${String(i).padStart(4, "0")}.swf`, Buffer.alloc(20_000, `content ${i} `)]);
  files.push([`data/version ${version}.swf`, Buffer.from(version)]);
  const entries = files.map(([path, content]) => tarEntry(path, content));
  const published = new Map(files.map(([path, content]) => [`/client/${path}`, content]));
  const publish = (name, data) => {
    published.set(`/game/${name}`, data);
    return { url: name, size: data.length, sha256: sha256(data) };
  };
  const sha256 = (data) => createHash("sha256").update(data).digest("hex");
  const list = files.map(([path, content]) => `${sha256(content)} ${content.length} ${path}\n`).join("");
  const components = {
    ruffle: publish("ruffle.tar.gz", gzipSync(tar([tarEntry("dofus", Buffer.from("ruffle"))]))),
    relay: publish("relay.tar.gz", gzipSync(tar([tarEntry("bin/java", Buffer.from("java"))]))),
  };
  const manifest = {
    format: 1,
    version,
    client: {
      list: publish("files.txt", Buffer.from(list)),
      files: files.length,
      totalSize: files.reduce((sum, [, content]) => sum + content.length, 0),
      archive: "client.tar",
      filesUrl: "../client/",
      config: publish("config.xml", Buffer.from("<config/>")),
    },
    platforms: Object.fromEntries(
      ["windows-x86_64", "darwin-x86_64", "darwin-aarch64", "linux-x86_64"].map((name) => [name, components])),
  };
  mkdirSync(directory, { recursive: true });
  const manifestPath = join(directory, "manifest.json");
  writeFileSync(manifestPath, JSON.stringify(manifest));
  publish("manifest.json", readFileSync(manifestPath));
  publish("manifest.json.sig", Buffer.from(sign(manifestPath)));

  const game = {
    version,
    files,
    /** Octets de l'archive envoyés avant de laisser la connexion muette, comme un réseau perdu. */
    stallArchiveAfter: null,
    archiveStarts: [],
    respond(request, response) {
      const path = decodeURIComponent(request.url);
      if (path === "/game/client.tar") {
        const start = Number(/^bytes=(\d+)-$/.exec(request.headers.range ?? "")?.[1] ?? 0);
        game.archiveStarts.push(start);
        const body = tar(entries).subarray(start);
        response.writeHead(start > 0 ? 206 : 200, { "Content-Length": body.length });
        if (game.stallArchiveAfter === null) response.end(body);
        else response.write(body.subarray(0, game.stallArchiveAfter));
      } else if (published.has(path)) {
        response.end(published.get(path));
      } else {
        response.writeHead(404).end();
      }
    },
  };
  return game;
}
