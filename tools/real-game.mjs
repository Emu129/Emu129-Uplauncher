// Le vrai jeu de production, pour check-uplauncher.mjs : seul le manifeste passe par ici, signé de nouveau avec la clé
// de test. Les fichiers viennent du site, et le manifeste d'origine garantit leur empreinte.
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const SITE = "https://dofus.rawz06.fr";

export async function mirrorGame({ directory, sign }) {
  const manifestPath = join(directory, "manifest.json");
  mkdirSync(directory, { recursive: true });
  const answer = await fetch(`${SITE}/game/manifest.json`);
  if (!answer.ok) throw new Error(`${answer.status} for the manifest`);
  writeFileSync(manifestPath, Buffer.from(await answer.arrayBuffer()));
  const own = new Map([
    ["/game/manifest.json", readFileSync(manifestPath)],
    ["/game/manifest.json.sig", Buffer.from(sign(manifestPath))],
  ]);
  return {
    version: JSON.parse(own.get("/game/manifest.json")).version,
    respond(request, response) {
      if (own.has(request.url)) response.end(own.get(request.url));
      else response.writeHead(302, { Location: SITE + request.url }).end();
    },
  };
}
