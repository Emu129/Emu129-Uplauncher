//! Installe le jeu dans un dossier, ou termine une installation interrompue.
//!
//!   client/   fichiers du jeu          ruffle/   lecteur, pour ce système
//!   relay/    relais vers le serveur   .alaxar/  état de l'installation
//!
//! Il n'y a pas d'état du téléchargement à tenir : à chaque passage, les fichiers présents sont comparés à la liste
//! signée et seuls ceux qui manquent, ou sont abîmés, sont téléchargés. Une coupure ne coûte que le fichier en cours.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, TryLockError};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use flate2::read::GzDecoder;
use reqwest::blocking::{Client as Http, Response};
use reqwest::{header::RANGE, StatusCode, Url};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::error::{Error, Result};
use super::manifest::{parse_files, Download, GameFile, Manifest};

const STATE_DIRECTORY: &str = ".alaxar";
/// Sans aucune donnée reçue pendant ce temps, la connexion est considérée comme coupée.
const NETWORK_TIMEOUT: Duration = Duration::from_secs(30);
const RETRY_DELAYS: [Duration; 4] = [
    Duration::from_secs(1),
    Duration::from_secs(3),
    Duration::from_secs(8),
    Duration::from_secs(15),
];
/// Au-delà, une archive unique est bien plus rapide qu'une requête par fichier.
const MAX_SEPARATE_FILES: usize = 200;
const PARALLEL_DOWNLOADS: usize = 8;
const TAR_BLOCK: u64 = 512;
/// Taille d'un bloc de disque : un petit fichier en occupe un entier.
const DISK_BLOCK: u64 = 4096;
/// Place prise par Ruffle ou le relais une fois extraits, par rapport à leur archive (mesuré : 3,3 au plus).
const UNPACKED_RATIO: u64 = 4;
const DISK_MARGIN: u64 = 100_000_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
}

/// Ce qui est installé, écrit une fois que tout est en place.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Installed {
    pub version: String,
    list: String,
    config: String,
    ruffle: String,
    relay: String,
}

impl Installed {
    pub fn read(directory: &Path) -> Option<Self> {
        let data = fs::read(directory.join(STATE_DIRECTORY).join("installed.json")).ok()?;
        serde_json::from_slice(&data).ok()
    }

    fn write(&self, directory: &Path) -> Result<()> {
        let state = directory.join(STATE_DIRECTORY);
        let temporary = state.join("installed.json.new");
        fs::write(&temporary, serde_json::to_vec_pretty(self).unwrap())?;
        fs::rename(temporary, state.join("installed.json"))?;
        Ok(())
    }
}

/// Place demandée par l'installation complète, et place libre là où elle ira.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Space {
    pub download: u64,
    pub needed: u64,
    pub available: u64,
}

pub struct Source {
    http: Http,
    base: Url,
    public_key: String,
    platform: String,
}

impl Source {
    pub fn new(base: &str, public_key: &str, platform: &str) -> Result<Self> {
        // Le même que le module de mise à jour, qui l'a peut-être déjà choisi. Déprécié faute de chiffrement
        // post-quantique : sans effet ici, rien de secret ne passe et la signature garantit le contenu.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        Ok(Self {
            http: Http::builder()
                .connect_timeout(NETWORK_TIMEOUT)
                .timeout(NETWORK_TIMEOUT)
                .build()?,
            base: Url::parse(base).map_err(|e| Error::Network(e.to_string()))?,
            public_key: public_key.into(),
            platform: platform.into(),
        })
    }

    pub fn manifest(&self) -> Result<Manifest> {
        retry(|| {
            let data = self.read("manifest.json")?;
            let signature = self.read("manifest.json.sig")?;
            Manifest::verify(
                &data,
                &String::from_utf8_lossy(&signature),
                &self.public_key,
            )
        })
    }

    pub fn space(&self, manifest: &Manifest, directory: &Path) -> Result<Space> {
        let components = manifest.components(&self.platform)?;
        let archives = components.ruffle.size + components.relay.size;
        let client = &manifest.client;
        Ok(Space {
            download: client.total_size + archives,
            needed: client.total_size
                + client.files as u64 * DISK_BLOCK / 2
                + archives * UNPACKED_RATIO
                + DISK_MARGIN,
            available: available_space(directory)?,
        })
    }

    fn get(&self, url: &str, start: u64) -> Result<Response> {
        let mut url = self
            .base
            .join(
                &url.replace('%', "%25")
                    .replace('#', "%23")
                    .replace('?', "%3F"),
            )
            .map_err(|e| Error::Content(e.to_string()))?;
        url.set_fragment(None);
        let mut request = self.http.get(url);
        if start > 0 {
            request = request.header(RANGE, format!("bytes={start}-"));
        }
        let response = request.send()?;
        // Un proxy qui redémarre répond 502 ou 503 : comme une coupure, il faut réessayer.
        if !response.status().is_success() {
            return Err(Error::Network(format!(
                "{} for {}",
                response.status(),
                response.url()
            )));
        }
        Ok(response)
    }

    fn read(&self, url: &str) -> Result<Vec<u8>> {
        Ok(self.get(url, 0)?.bytes()?.to_vec())
    }

    /// Télécharge et vérifie. `advance` reçoit les octets au fil de l'eau, et leur retrait en cas d'échec.
    fn download(&self, download: &Download, advance: &dyn Fn(i64)) -> Result<Vec<u8>> {
        retry(|| {
            let mut data = Vec::with_capacity(download.size as usize);
            let result = (|| {
                // Une taille annoncée fausse ne doit pas remplir la mémoire.
                let mut body = self.get(&download.url, 0)?.take(download.size + 1);
                let mut buffer = [0; 65_536];
                loop {
                    let length = body
                        .read(&mut buffer)
                        .map_err(|e| Error::Network(e.to_string()))?;
                    if length == 0 {
                        break;
                    }
                    data.extend_from_slice(&buffer[..length]);
                    advance(length as i64);
                }
                if sha256(&data) != download.sha256 {
                    return Err(Error::Content(format!(
                        "wrong content for {}",
                        download.url
                    )));
                }
                Ok(())
            })();
            if result.is_err() {
                advance(-(data.len() as i64));
            }
            result.map(|()| data)
        })
    }
}

/// Réessaie après une coupure ou un fichier abîmé, en attendant de plus en plus longtemps.
fn retry<T>(mut action: impl FnMut() -> Result<T>) -> Result<T> {
    let mut delays = RETRY_DELAYS.iter();
    loop {
        match action() {
            Err(error @ (Error::Network(_) | Error::Content(_))) => match delays.next() {
                Some(delay) => {
                    log::warn!("New attempt in {delay:?}: {error}");
                    thread::sleep(*delay);
                }
                None => return Err(error),
            },
            result => return result,
        }
    }
}

/// Une installation a commencé ici, terminée ou non.
pub fn is_started(directory: &Path) -> bool {
    directory.join(STATE_DIRECTORY).is_dir()
}

/// Dossier où installer quand le joueur choisit `chosen` : lui-même s'il est vide ou contient déjà le jeu, sinon un
/// sous-dossier. On ne mélange jamais le jeu avec les fichiers du joueur.
pub fn target_directory(chosen: &Path) -> Result<PathBuf> {
    let usable = |directory: &Path| -> Result<bool> {
        match fs::read_dir(directory) {
            Ok(mut entries) => Ok(is_started(directory) || entries.next().is_none()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
            Err(e) => Err(e.into()),
        }
    };
    if usable(chosen)? {
        return Ok(chosen.into());
    }
    let inside = chosen.join("Alaxar");
    if usable(&inside)? {
        Ok(inside)
    } else {
        Err(Error::NotEmpty)
    }
}

/// Place libre sur le disque de ce dossier, qui n'existe peut-être pas encore.
fn available_space(directory: &Path) -> Result<u64> {
    let existing = directory
        .ancestors()
        .find(|ancestor| ancestor.is_dir())
        .unwrap_or(directory);
    Ok(fs4::available_space(existing)?)
}

/// Installe la version publiée et renvoie ce qui est en place. Reprend là où un passage précédent s'est arrêté.
pub fn install(
    source: &Source,
    directory: &Path,
    on_progress: &(dyn Fn(Progress) + Sync),
) -> Result<Installed> {
    let state = directory.join(STATE_DIRECTORY);
    fs::create_dir_all(&state)?;
    let lock = File::create(state.join("lock"))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Err(Error::Busy),
        Err(TryLockError::Error(error)) => return Err(error.into()),
    }

    let mut manifest = source.manifest()?;
    loop {
        match install_version(source, &manifest, directory, on_progress) {
            // Le site a pu publier une autre version pendant le téléchargement : on continue avec elle.
            Err(error @ (Error::Content(_) | Error::Network(_))) => {
                let current = source.manifest()?;
                if current.client.list.sha256 == manifest.client.list.sha256
                    && current.version == manifest.version
                {
                    return Err(error);
                }
                log::info!(
                    "Version {} published during the installation of {}",
                    current.version,
                    manifest.version
                );
                manifest = current;
            }
            result => return result,
        }
    }
}

struct Tracker<'a> {
    total: u64,
    done: AtomicU64,
    on_progress: &'a (dyn Fn(Progress) + Sync),
}

impl Tracker<'_> {
    fn advance(&self, bytes: i64) {
        let done = self
            .done
            .fetch_add(bytes as u64, Ordering::Relaxed)
            .wrapping_add(bytes as u64);
        (self.on_progress)(Progress {
            done: done.min(self.total),
            total: self.total,
        });
    }
}

fn install_version(
    source: &Source,
    manifest: &Manifest,
    directory: &Path,
    on_progress: &(dyn Fn(Progress) + Sync),
) -> Result<Installed> {
    let components = manifest.components(&source.platform)?;
    let previous = Installed::read(directory).unwrap_or_default();
    let mut state = PartialState::read(directory);
    let client = directory.join("client");

    let files = parse_files(&source.download(&manifest.client.list, &|_| {})?)?;
    let mut missing = missing_files(&client, &files)?;
    let new_components: Vec<(&str, &Download)> =
        [("ruffle", &components.ruffle), ("relay", &components.relay)]
            .into_iter()
            .filter(|(name, download)| {
                state.0.get(*name) != Some(&download.sha256) || !directory.join(name).is_dir()
            })
            .collect();

    let client_size: u64 = missing.iter().map(|index| files[*index].size).sum();
    let archives: u64 = new_components.iter().map(|(_, d)| d.size).sum();
    let tracker = Tracker {
        total: client_size + archives,
        done: AtomicU64::new(0),
        on_progress,
    };
    log::info!(
        "Installing the game {}: {} files and {} components to download, {} bytes",
        manifest.version,
        missing.len(),
        new_components.len(),
        tracker.total
    );
    let needed = client_size
        + missing.len() as u64 * DISK_BLOCK / 2
        + archives * UNPACKED_RATIO
        + if tracker.total > 0 { DISK_MARGIN } else { 0 };
    let available = available_space(directory)?;
    if available < needed {
        return Err(Error::DiskFull { needed, available });
    }
    tracker.advance(0);

    for (name, download) in new_components {
        let archive = source.download(download, &|bytes| tracker.advance(bytes))?;
        state.0.remove(name);
        state.write(directory)?;
        unpack(&archive, directory, name)?;
        state.0.insert(name.into(), download.sha256.clone());
        state.write(directory)?;
    }

    if missing.len() > MAX_SEPARATE_FILES {
        download_archive(source, manifest, &client, &files, &mut missing, &tracker)?;
    }
    download_files(source, manifest, &client, &files, missing, &tracker)?;
    let config = source.download(&manifest.client.config, &|_| {})?;
    write_file(&client.join("config.xml"), &config)?;

    let installed = Installed {
        version: manifest.version.clone(),
        list: manifest.client.list.sha256.clone(),
        config: manifest.client.config.sha256.clone(),
        ruffle: components.ruffle.sha256.clone(),
        relay: components.relay.sha256.clone(),
    };
    if installed != previous {
        installed.write(directory)?;
    }
    log::info!("Game {} installed", installed.version);
    Ok(installed)
}

/// Composants déjà extraits : une installation interrompue après eux ne les retélécharge pas.
#[derive(Default)]
struct PartialState(HashMap<String, String>);

impl PartialState {
    fn path(directory: &Path) -> PathBuf {
        directory.join(STATE_DIRECTORY).join("components.json")
    }

    fn read(directory: &Path) -> Self {
        fs::read(Self::path(directory))
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .map(Self)
            .unwrap_or_default()
    }

    fn write(&self, directory: &Path) -> Result<()> {
        fs::write(Self::path(directory), serde_json::to_vec(&self.0).unwrap())?;
        Ok(())
    }
}

/// Place d'un fichier dans la liste. Les listes de fichiers à traiter sont triées, comme l'archive.
type Index = usize;

fn missing_files(client: &Path, files: &[GameFile]) -> Result<Vec<Index>> {
    let missing = Mutex::new(Vec::new());
    in_parallel(files.len(), |index| {
        let file = &files[index];
        let path = client.join(&file.path);
        let intact = fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() == file.size)
            && fs::read(&path).is_ok_and(|data| sha256(&data) == file.sha256);
        if !intact {
            missing.lock().unwrap().push(index);
        }
        Ok(())
    })?;
    let mut missing = missing.into_inner().unwrap();
    missing.sort_unstable();
    Ok(missing)
}

/// Exécute `action` pour chaque numéro, sur plusieurs fils. S'arrête à la première erreur.
fn in_parallel(count: usize, action: impl Fn(usize) -> Result<()> + Sync) -> Result<()> {
    let next = AtomicUsize::new(0);
    let failure = Mutex::new(None);
    thread::scope(|scope| {
        for _ in 0..PARALLEL_DOWNLOADS.min(count) {
            scope.spawn(|| {
                while failure.lock().unwrap().is_none() {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    if index >= count {
                        return;
                    }
                    if let Err(error) = action(index) {
                        failure.lock().unwrap().get_or_insert(error);
                    }
                }
            });
        }
    });
    failure.into_inner().unwrap().map_or(Ok(()), Err)
}

/// Début de chaque fichier dans l'archive : un bloc d'en-tête, le contenu, puis de quoi finir le bloc.
fn archive_offsets(files: &[GameFile]) -> Vec<u64> {
    files
        .iter()
        .scan(0, |position, file| {
            let start = *position;
            *position += TAR_BLOCK + file.size.div_ceil(TAR_BLOCK) * TAR_BLOCK;
            Some(start)
        })
        .collect()
}

/// Lit l'archive à partir du premier fichier manquant. Après une coupure, repart du premier qui manque encore.
/// Un fichier abîmé reste dans `missing` : il sera repris seul.
fn download_archive(
    source: &Source,
    manifest: &Manifest,
    client: &Path,
    files: &[GameFile],
    missing: &mut Vec<Index>,
    tracker: &Tracker,
) -> Result<()> {
    let offsets = archive_offsets(files);
    let by_path: HashMap<&str, Index> = files
        .iter()
        .enumerate()
        .map(|(index, file)| (file.path.as_str(), index))
        .collect();
    let mut delays = RETRY_DELAYS.iter();
    loop {
        let Some(&first) = missing.first() else {
            return Ok(());
        };
        let mut remaining: HashSet<Index> = missing.iter().copied().collect();
        let before = remaining.len();
        let result = read_archive(
            source,
            &manifest.client.archive,
            offsets[first],
            |path, data| {
                let Some(&index) = by_path.get(path) else {
                    return Err(Error::Content(format!(
                        "unknown file in the archive: {path}"
                    )));
                };
                if remaining.contains(&index) && sha256(data) == files[index].sha256 {
                    write_file(&client.join(path), data)?;
                    remaining.remove(&index);
                    tracker.advance(data.len() as i64);
                }
                Ok(())
            },
        );
        missing.retain(|index| remaining.contains(index));
        match result {
            Err(Error::Network(reason)) => {
                if missing.len() < before {
                    delays = RETRY_DELAYS.iter();
                }
                let Some(delay) = delays.next() else {
                    return Err(Error::Network(reason));
                };
                log::warn!(
                    "Download interrupted, {} files left, resuming in {delay:?}: {reason}",
                    missing.len()
                );
                thread::sleep(*delay);
            }
            result => return result,
        }
    }
}

fn read_archive(
    source: &Source,
    url: &str,
    start: u64,
    mut on_file: impl FnMut(&str, &[u8]) -> Result<()>,
) -> Result<()> {
    let network = |error: io::Error| Error::Network(error.to_string());
    let response = source.get(url, start)?;
    // 200 : le serveur renvoie tout depuis le début. Les fichiers déjà en place seront ignorés.
    if start > 0 && response.status() == StatusCode::PARTIAL_CONTENT {
        log::info!("Resuming the archive at byte {start}");
    }
    let mut archive = tar::Archive::new(io::BufReader::with_capacity(1 << 18, response));
    let mut data = Vec::new();
    for entry in archive.entries().map_err(network)? {
        let mut entry = entry.map_err(network)?;
        let path = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
        data.clear();
        entry.read_to_end(&mut data).map_err(network)?;
        if data.len() as u64 != entry.size() {
            return Err(Error::Network("archive cut short".into()));
        }
        on_file(&path, &data)?;
    }
    Ok(())
}

fn download_files(
    source: &Source,
    manifest: &Manifest,
    client: &Path,
    files: &[GameFile],
    missing: Vec<Index>,
    tracker: &Tracker,
) -> Result<()> {
    in_parallel(missing.len(), |position| {
        let file = &files[missing[position]];
        let download = Download {
            url: format!("{}{}", manifest.client.files_url, file.path),
            size: file.size,
            sha256: file.sha256.clone(),
        };
        let data = source.download(&download, &|bytes| tracker.advance(bytes))?;
        write_file(&client.join(&file.path), &data)
    })
}

fn write_file(path: &Path, data: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, data)?;
    Ok(())
}

/// Extrait à côté, puis remplace d'un coup : un composant n'est jamais à moitié là.
fn unpack(archive: &[u8], directory: &Path, name: &str) -> Result<()> {
    let target = directory.join(name);
    let temporary = directory.join(STATE_DIRECTORY).join(name);
    for old in [&temporary, &target] {
        if old.exists() {
            fs::remove_dir_all(old)?;
        }
    }
    fs::create_dir_all(&temporary)?;
    tar::Archive::new(GzDecoder::new(archive)).unpack(&temporary)?;
    fs::rename(temporary, target)?;
    Ok(())
}

fn sha256(data: &[u8]) -> String {
    use std::fmt::Write;
    Sha256::digest(data)
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

#[cfg(test)]
#[path = "install_tests.rs"]
mod tests;
