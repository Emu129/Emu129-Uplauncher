//! Liste des fichiers du jeu, publiée par Emu129-client-ruffle sous /game/ (voir son tools/game-manifest.mjs).
//!
//! manifest.json est signé avec la clé de l'Uplauncher et porte l'empreinte de tout le reste : rien n'est écrit ni
//! lancé sans venir de lui.

use std::collections::BTreeMap;
use std::path::{Component, Path};

use base64::{engine::general_purpose::STANDARD, Engine};
use minisign_verify::{PublicKey, Signature};
use serde::{Deserialize, Serialize};

use super::error::{Error, Result};

/// Format lu par cette version. Un format plus récent demande un Uplauncher plus récent.
const FORMAT: u32 = 1;

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub version: String,
    pub client: Client,
    platforms: BTreeMap<String, Components>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Client {
    pub list: Download,
    pub files: usize,
    pub total_size: u64,
    pub archive: String,
    pub files_url: String,
    pub config: Download,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Components {
    pub(super) ruffle: Download,
    /// Absent des versions publiées avant lui.
    flash: Option<Download>,
    relay: Download,
}

/// Programme qui ouvre le client. Les deux lisent les mêmes fichiers du jeu.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Player {
    #[default]
    Ruffle,
    Flash,
}

impl Player {
    /// Son dossier dans celui du jeu, et son nom dans installed.json.
    pub fn name(self) -> &'static str {
        match self {
            Self::Ruffle => "ruffle",
            Self::Flash => "flash",
        }
    }
}

impl Components {
    pub fn has_flash(&self) -> bool {
        self.flash.is_some()
    }

    /// Ce qu'il faut pour jouer avec `player`. Ruffle est toujours là : c'est lui qui sert si Flash n'est pas proposé.
    pub fn wanted(&self, player: Player) -> Vec<(&'static str, &Download)> {
        let mut wanted = vec![("ruffle", &self.ruffle), ("relay", &self.relay)];
        if let (Player::Flash, Some(flash)) = (player, &self.flash) {
            wanted.push((player.name(), flash));
        }
        wanted
    }
}

/// Un fichier à télécharger. L'adresse est relative à celle de manifest.json.
#[derive(Clone, Debug, Deserialize)]
pub struct Download {
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

/// Un fichier du client : une ligne de files.txt.
#[derive(Clone, Debug, PartialEq)]
pub struct GameFile {
    pub sha256: String,
    pub size: u64,
    pub path: String,
}

impl Manifest {
    /// Vérifie la signature (encodée comme celles de Tauri) avant de lire quoi que ce soit.
    pub fn verify(data: &[u8], signature: &str, public_key: &str) -> Result<Self> {
        let invalid = |reason: String| Error::Signature(reason);
        let public_key =
            PublicKey::decode(&decode(public_key)?).map_err(|e| invalid(e.to_string()))?;
        let signature =
            Signature::decode(&decode(signature)?).map_err(|e| invalid(e.to_string()))?;
        public_key
            .verify(data, &signature, false)
            .map_err(|e| invalid(e.to_string()))?;

        #[derive(Deserialize)]
        struct Header {
            format: u32,
        }
        let unreadable = |e: serde_json::Error| Error::Content(format!("manifest.json: {e}"));
        let header: Header = serde_json::from_slice(data).map_err(unreadable)?;
        if header.format != FORMAT {
            return Err(Error::UplauncherTooOld(header.format));
        }
        serde_json::from_slice(data).map_err(unreadable)
    }

    pub fn components(&self, platform: &str) -> Result<&Components> {
        self.platforms
            .get(platform)
            .ok_or_else(|| Error::Content(format!("no components for {platform}")))
    }
}

#[cfg(test)]
impl Manifest {
    pub fn platforms_mut(&mut self) -> &mut BTreeMap<String, Components> {
        &mut self.platforms
    }
}

fn decode(encoded: &str) -> Result<String> {
    STANDARD
        .decode(encoded.trim())
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .ok_or_else(|| Error::Signature("unreadable key or signature".into()))
}

pub fn parse_files(list: &[u8]) -> Result<Vec<GameFile>> {
    let text = std::str::from_utf8(list).map_err(|e| Error::Content(e.to_string()))?;
    text.lines()
        .map(|line| {
            let invalid = || Error::Content(format!("invalid line: {line}"));
            let mut fields = line.splitn(3, ' ');
            let sha256 = fields.next().ok_or_else(invalid)?;
            let size = fields
                .next()
                .and_then(|size| size.parse().ok())
                .ok_or_else(invalid)?;
            let path = fields
                .next()
                .filter(|path| is_safe(path))
                .ok_or_else(invalid)?;
            Ok(GameFile {
                sha256: sha256.into(),
                size,
                path: path.into(),
            })
        })
        .collect()
}

/// Un chemin qui reste dans le dossier du client, sous tous les systèmes.
fn is_safe(path: &str) -> bool {
    !path.is_empty()
        && !path.contains(['\\', ':'])
        && Path::new(path)
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Clé jetable, créée pour ce test, et signature de DATA par « tauri signer sign ».
    const PUBLIC_KEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDVCOTU1RUNGODUzRTRDN0MKUldSOFRENkZ6MTZWVzBqM1hnUVJhaTdEQzNFRWtjTkxXekRzT241c1pVZDBucXBFUFV4dE5XSEYK";
    const SIGNATURE: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVSOFRENkZ6MTZWV3hpOHBjWVd5ZUtNZEhhZk15MDlBMTY0bVZJWnZZMUU2ZElqSWpzcUs0ZlZWQ011aWVnWGtzUzc1MitaZ2lBc1pNZ1U1VXdJQjVZaVVIV2lyTEc0QlFZPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk4MTM0ODU1CWZpbGU6bWFuaWZlc3QuanNvbgpOdGJHcURyc2VnYlI5MUVQYlptWGtzYVNKT2lHWlRtY1d6NVVVaFR2U005bnRqcmx1b2poM0NsQWRXTVZuZGtkUVo0Mm0xZnhobTloa0hkd053MjRDQT09Cg==";
    const DATA: &[u8] = include_bytes!("testdata/manifest.json");

    #[test]
    fn reads_a_signed_manifest() {
        let manifest = Manifest::verify(DATA, SIGNATURE, PUBLIC_KEY).unwrap();
        assert_eq!(manifest.version, "1.0.99");
        assert!(manifest.components("linux-x86_64").is_ok());
        assert!(manifest.components("plan9-mips").is_err());
    }

    #[test]
    fn refuses_a_modified_manifest() {
        let modified = String::from_utf8(DATA.to_vec())
            .unwrap()
            .replace("1.0.99", "1.0.98");
        let result = Manifest::verify(modified.as_bytes(), SIGNATURE, PUBLIC_KEY);
        assert!(matches!(result, Err(Error::Signature(_))));
    }

    #[test]
    fn refuses_the_key_of_someone_else() {
        let config = include_str!("../../tauri.conf.json");
        let config: serde_json::Value = serde_json::from_str(config).unwrap();
        let our_key = config["plugins"]["updater"]["pubkey"].as_str().unwrap();
        let result = Manifest::verify(DATA, SIGNATURE, our_key);
        assert!(matches!(result, Err(Error::Signature(_))));
    }

    #[test]
    fn reads_paths_with_spaces() {
        let files = parse_files(b"ab 12 data/my file.swf\ncd 0 loader.swf\n").unwrap();
        assert_eq!(files[0].path, "data/my file.swf");
        assert_eq!(files[0].size, 12);
        assert_eq!(files[1].path, "loader.swf");
    }

    #[test]
    fn refuses_paths_outside_the_game() {
        for path in ["../a", "/etc/a", "a/../../b", "C:/a", "a\\..\\b", ""] {
            assert!(
                parse_files(format!("ab 1 {path}\n").as_bytes()).is_err(),
                "{path}"
            );
        }
    }
}
