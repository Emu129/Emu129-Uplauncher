import assert from "node:assert/strict";
import { test } from "node:test";
import { buildManifest, keyId } from "./update-manifest.mjs";

const FILES = ["Alaxar_1.2.3_x64-setup.exe", "Alaxar_1.2.3_x64-setup.exe.sig", "Alaxar.app.tar.gz",
  "Alaxar.app.tar.gz.sig", "Alaxar_1.2.3_amd64.AppImage", "Alaxar_1.2.3_amd64.AppImage.sig", "Alaxar_1.2.3_universal.dmg"];
const options = { version: "1.2.3", baseUrl: "https://example.org/v1.2.3/", files: FILES,
  readSignature: (file) => `signature of ${file}\n` };

test("lists every platform with its own package and signature", () => {
  const { version, platforms } = buildManifest(options);
  assert.equal(version, "1.2.3");
  assert.deepEqual(Object.keys(platforms).sort(), ["darwin-aarch64", "darwin-x86_64", "linux-x86_64", "windows-x86_64"]);
  assert.equal(platforms["linux-x86_64"].url, "https://example.org/v1.2.3/Alaxar_1.2.3_amd64.AppImage");
  assert.equal(platforms["linux-x86_64"].signature, "signature of Alaxar_1.2.3_amd64.AppImage");
  assert.deepEqual(platforms["darwin-aarch64"], platforms["darwin-x86_64"]);
});

test("refuses a missing platform", () => {
  assert.throws(() => buildManifest({ ...options, files: FILES.filter((f) => !f.includes("setup")) }), /windows/);
});

test("refuses an empty signature", () => {
  assert.throws(() => buildManifest({ ...options, readSignature: () => "\n" }), /Empty signature/);
});

// Clé publique ou signature réduite à ce que keyId lit : deux octets d'algorithme, huit de numéro, puis le reste.
const encoded = (id) => Buffer.from(`untrusted comment: test\n${
  Buffer.concat([Buffer.from("Ed"), Buffer.from(id, "hex"), Buffer.alloc(32)]).toString("base64")}\n`).toString("base64");

test("accepts only packages signed with our key", () => {
  const [ours, other] = ["0011223344556677", "8899aabbccddeeff"];
  assert.equal(keyId(encoded(ours)), ours);
  assert.ok(buildManifest({ ...options, publicKey: encoded(ours), readSignature: () => encoded(ours) }));
  assert.throws(() => buildManifest({ ...options, publicKey: encoded(ours), readSignature: () => encoded(other) }),
    /not signed with the key/);
});
