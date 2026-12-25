//! Met un dossier au niveau du jeu publié : première installation, reprise, mise à jour ou réparation.
//!
//!   client/   fichiers du jeu          ruffle/   lecteur, pour ce système
//!   relay/    relais vers le serveur   flash/    lecteur d'Adobe, si le joueur le choisit
//!   .alaxar/  état de l'installation
//!
//! Tout se prépare dans .alaxar/update/, puis se met en place d'un coup, sans réseau : jusque-là, la version
//! installée reste utilisable. Il n'y a pas d'état du téléchargement à tenir : ce qui est déjà préparé est comparé à
//! la liste signée, et seul ce qui manque est téléchargé. Une coupure ne coûte que le fichier en cours.

use std::collections::{BTreeMap, HashMap, HashSet};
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
use super::manifest::{parse_files, Download, GameFile, Manifest, Player};

const STATE_DIRECTORY: &str = ".alaxar";
const UPDATE_DIRECTORY: &str = "update";
const CONFIG: &str = "config.xml";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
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
/// Place prise par un composant une fois extrait, par rapport à leur archive (mesuré : 3,3 au plus).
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
    /// Empreinte de la liste des fichiers, gardée à côté dans files.txt.
    list: String,
    config: String,
    /// Empreinte de l'archive de chaque composant.
    components: BTreeMap<String, String>,
    /// Cette version propose aussi le lecteur Flash.
    #[serde(default)]
    pub has_flash: bool,
}

impl Installed {
    pub fn read(directory: &Path) -> Option<Self> {
        read_json(&directory.join(STATE_DIRECTORY).join("installed.json"))
    }

    /// Lecteur avec lequel ouvrir le jeu : celui du joueur, si son installation a pu se faire.
    pub fn player(&self, wanted: Player) -> Player {
        if self.components.contains_key(wanted.name()) {
            wanted
        } else {
            Player::default()
        }
    }

    fn of(manifest: &Manifest, source: &Source) -> Result<Self> {
        let components = manifest.components(&source.platform)?;
        Ok(Self {
            version: manifest.version.clone(),
            list: manifest.client.list.sha256.clone(),
            config: manifest.client.config.sha256.clone(),
            components: components
                .wanted(source.player)
                .into_iter()
                .map(|(name, download)| (name.into(), download.sha256.clone()))
                .collect(),
            has_flash: components.has_flash(),
        })
    }

    /// Fichiers installés, si leur liste est bien celle de cette version.
    fn files(&self, directory: &Path) -> Option<Vec<GameFile>> {
        let list = fs::read(directory.join(STATE_DIRECTORY).join("files.txt")).ok()?;
        if sha256(&list) != self.list {
            return None;
        }
        parse_files(&list).ok()
    }
}

/// Mise à jour entièrement préparée, qu'il ne reste qu'à mettre en place. Écrite en dernier dans .alaxar/update/.
#[derive(Deserialize, Serialize)]
struct Ready {
    installed: Installed,
    /// Fichiers du client à remplacer ou ajouter.
    files: Vec<String>,
    /// Fichiers de l'ancienne version qui n'existent plus. Ceux du joueur n'y sont jamais.
    removed: Vec<String>,
    components: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Check {
    /// Se fie à la liste de la version installée : seules la présence et la taille des fichiers sont vérifiées.
    Quick,
    /// Relit tous les fichiers et remet les composants à neuf.
    Full,
}

/// Place demandée par l'installation complète, et place libre là où elle ira.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Space {
    pub download: u64,
    pub needed: u64,
    pub available: u64,
}

pub fn http_client() -> Http {
    // Le même que le module de mise à jour, qui l'a peut-être déjà choisi. Déprécié faute de chiffrement
    // post-quantique : sans effet ici, rien de secret ne passe et la signature garantit le contenu.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    Http::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(NETWORK_TIMEOUT)
        .build()
        .expect("valid HTTP settings")
}

pub struct Source {
    http: Http,
    base: Url,
    public_key: String,
    platform: String,
    player: Player,
}

impl Source {
    pub fn new(base: &str, public_key: &str, platform: &str, player: Player) -> Result<Self> {
        Ok(Self {
            http: http_client(),
            base: Url::parse(base).map_err(|e| Error::Network(e.to_string()))?,
            public_key: public_key.into(),
            platform: platform.into(),
            player,
        })
    }

    /// Adresse du site, où mène aussi le relais.
    pub fn server(&self) -> String {
        self.base.origin().ascii_serialization()
    }

    pub fn manifest(&self) -> Result<Manifest> {
        retry(|| self.manifest_now())
    }

    fn manifest_now(&self) -> Result<Manifest> {
        let data = self.read("manifest.json")?;
        let signature = String::from_utf8_lossy(&self.read("manifest.json.sig")?).into_owned();
        Manifest::verify(&data, &signature, &self.public_key)
    }

    pub fn space(&self, manifest: &Manifest, directory: &Path) -> Result<Space> {
        let components = manifest.components(&self.platform)?;
        let wanted = components.wanted(self.player);
        let archives: u64 = wanted.iter().map(|(_, download)| download.size).sum();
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

/// Met le dossier au niveau de la version publiée et renvoie ce qui est en place. Reprend là où un passage précédent
/// s'est arrêté. En cas d'erreur, la version déjà installée reste utilisable, sauf si `is_half_placed`.
pub fn install(
    source: &Source,
    directory: &Path,
    check: Check,
    on_progress: &(dyn Fn(Progress) + Sync),
) -> Result<Installed> {
    fs::create_dir_all(directory.join(STATE_DIRECTORY))?;
    let _lock = lock(directory, File::try_lock)?;

    place(directory)?;
    // Avec un jeu déjà installé, le joueur sans réseau ne doit pas attendre : un seul essai.
    let mut manifest = match Installed::read(directory) {
        Some(_) => source.manifest_now()?,
        None => source.manifest()?,
    };
    loop {
        match prepare(source, &manifest, directory, check, on_progress) {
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
            Err(error) => return Err(error),
            Ok(()) => break,
        }
    }
    place(directory)?;
    Installed::of(&manifest, source)
}

/// À garder tant que le jeu est ouvert : la mise à jour attend. Plusieurs fenêtres peuvent le tenir ensemble.
pub fn lock_for_playing(directory: &Path) -> Result<File> {
    lock(directory, File::try_lock_shared)
}

fn lock(
    directory: &Path,
    try_lock: impl Fn(&File) -> std::result::Result<(), TryLockError>,
) -> Result<File> {
    let file = File::create(directory.join(STATE_DIRECTORY).join("lock"))?;
    match try_lock(&file) {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(Error::Busy),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

/// La mise en place d'une version a été interrompue : le jeu mélange deux versions tant qu'elle n'est pas finie.
pub fn is_half_placed(directory: &Path) -> bool {
    ready_path(directory).exists()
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

/// Télécharge dans .alaxar/update/ tout ce qui change, sans toucher à la version installée.
fn prepare(
    source: &Source,
    manifest: &Manifest,
    directory: &Path,
    check: Check,
    on_progress: &(dyn Fn(Progress) + Sync),
) -> Result<()> {
    let components = manifest.components(&source.platform)?;
    let target = Installed::of(manifest, source)?;
    let previous = Installed::read(directory).unwrap_or_default();
    let previous_files = previous.files(directory);
    let client = directory.join("client");
    let update = directory.join(STATE_DIRECTORY).join(UPDATE_DIRECTORY);
    let staged_client = update.join("client");

    let list_path = directory.join(STATE_DIRECTORY).join("files.txt");
    let list = match fs::read(&list_path) {
        Ok(list) if sha256(&list) == target.list => list,
        _ => source.download(&manifest.client.list, &|_| {})?,
    };
    let files = parse_files(&list)?;

    let all: Vec<Index> = (0..files.len()).collect();
    let changed = match (&previous_files, check) {
        (Some(previous_files), Check::Quick) => {
            let known: HashMap<&str, &str> = previous_files
                .iter()
                .map(|file| (file.path.as_str(), file.sha256.as_str()))
                .collect();
            select(&all, |index| {
                let file = &files[index];
                known.get(file.path.as_str()) != Some(&file.sha256.as_str())
                    || !has_size(&client, file)
            })
        }
        _ => select(&all, |index| !is_intact(&client, &files[index])),
    };
    let mut missing = select(&changed, |index| !is_intact(&staged_client, &files[index]));

    let wanted: Vec<(&str, &Download)> = components
        .wanted(source.player)
        .into_iter()
        .filter(|(name, download)| {
            check == Check::Full
                || previous.components.get(*name) != Some(&download.sha256)
                || !directory.join(name).is_dir()
        })
        .collect();
    let new_config =
        check == Check::Full || previous.config != target.config || !client.join(CONFIG).is_file();

    if changed.is_empty() && wanted.is_empty() && !new_config && previous == target {
        log::info!("Game {} up to date", target.version);
        return Ok(());
    }

    let downloads: Vec<&(&str, &Download)> = wanted
        .iter()
        .filter(|(name, download)| !staged_component(&update, name, &download.sha256).is_dir())
        .collect();
    let client_size: u64 = missing.iter().map(|index| files[*index].size).sum();
    let archives: u64 = downloads.iter().map(|(_, d)| d.size).sum();
    let tracker = Tracker {
        total: client_size + archives,
        done: AtomicU64::new(0),
        on_progress,
    };
    log::info!(
        "Installing the game {}: {} files and {} components to download, {} bytes",
        manifest.version,
        missing.len(),
        downloads.len(),
        tracker.total
    );
    if tracker.total > 0 {
        let needed = client_size
            + missing.len() as u64 * DISK_BLOCK / 2
            + archives * UNPACKED_RATIO
            + DISK_MARGIN;
        let available = available_space(directory)?;
        if available < needed {
            return Err(Error::DiskFull { needed, available });
        }
        tracker.advance(0);
    }

    fs::create_dir_all(&staged_client)?;
    for (name, download) in downloads {
        let archive = source.download(download, &|bytes| tracker.advance(bytes))?;
        unpack(
            &archive,
            &update,
            &staged_component(&update, name, &download.sha256),
        )?;
    }
    if missing.len() > MAX_SEPARATE_FILES {
        download_archive(
            source,
            manifest,
            &staged_client,
            &files,
            &mut missing,
            &tracker,
        )?;
    }
    download_files(source, manifest, &staged_client, &files, missing, &tracker)?;

    let mut ready_files: Vec<String> = changed.iter().map(|i| files[*i].path.clone()).collect();
    if new_config {
        let config = source.download(&manifest.client.config, &|_| {})?;
        write_file(&staged_client.join(CONFIG), &config)?;
        ready_files.push(CONFIG.into());
    }
    let current: HashSet<&str> = files.iter().map(|file| file.path.as_str()).collect();
    let removed = previous_files
        .unwrap_or_default()
        .into_iter()
        .map(|file| file.path)
        .filter(|path| path != CONFIG && !current.contains(path.as_str()))
        .collect();
    fs::write(update.join("files.txt"), list)?;
    let ready = Ready {
        components: wanted.iter().map(|(name, _)| name.to_string()).collect(),
        files: ready_files,
        removed,
        installed: target,
    };
    // En dernier, et par renommage : sa présence veut dire que tout le reste est là.
    let temporary = update.join("ready.json.new");
    fs::write(&temporary, serde_json::to_vec(&ready).unwrap())?;
    fs::rename(temporary, ready_path(directory))?;
    Ok(())
}

/// Met en place ce que `prepare` a fini de préparer. Interrompue, elle reprend au passage suivant : chaque étape déjà
/// faite est simplement sautée.
fn place(directory: &Path) -> Result<()> {
    let Some(ready) = read_json::<Ready>(&ready_path(directory)) else {
        return Ok(());
    };
    let state = directory.join(STATE_DIRECTORY);
    let update = state.join(UPDATE_DIRECTORY);
    let staged_client = update.join("client");
    let client = directory.join("client");

    for path in &ready.removed {
        remove_with_empty_parents(&client, path)?;
    }
    if !client.exists() && staged_client.is_dir() {
        // Première installation : un seul renommage au lieu de dizaines de milliers.
        fs::rename(&staged_client, &client)?;
    }
    for path in &ready.files {
        let staged = staged_client.join(path);
        if staged.is_file() {
            let target = client.join(path);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::rename(staged, target)?;
        }
    }
    for name in &ready.components {
        let sha256 = &ready.installed.components[name];
        let staged = staged_component(&update, name, sha256);
        if staged.is_dir() {
            let target = directory.join(name);
            if target.exists() {
                fs::remove_dir_all(&target)?;
            }
            fs::rename(staged, target)?;
        }
    }
    // Lecteur que le joueur n'utilise plus.
    let unused = directory.join(Player::Flash.name());
    if !ready
        .installed
        .components
        .contains_key(Player::Flash.name())
        && unused.exists()
    {
        fs::remove_dir_all(unused)?;
    }
    let list = update.join("files.txt");
    if list.is_file() {
        fs::rename(list, state.join("files.txt"))?;
    }
    write_json(&state.join("installed.json"), &ready.installed)?;
    // ready.json d'abord : sans lui, le reste du dossier n'est plus qu'un brouillon.
    fs::remove_file(ready_path(directory))?;
    if let Err(error) = fs::remove_dir_all(&update) {
        log::warn!("Cannot delete the update folder: {error}");
    }
    log::info!("Game {} installed", ready.installed.version);
    Ok(())
}

fn ready_path(directory: &Path) -> PathBuf {
    directory
        .join(STATE_DIRECTORY)
        .join(UPDATE_DIRECTORY)
        .join("ready.json")
}

/// L'empreinte est dans le nom : un composant préparé pour une autre version n'est jamais pris pour le bon.
fn staged_component(update: &Path, name: &str, sha256: &str) -> PathBuf {
    update.join(format!("{name}-{}", &sha256[..sha256.len().min(16)]))
}

fn remove_with_empty_parents(client: &Path, path: &str) -> Result<()> {
    let path = client.join(path);
    match fs::remove_file(&path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }
    // S'arrête au premier dossier qui n'est pas vide.
    for parent in path.ancestors().skip(1).take_while(|p| *p != client) {
        if fs::remove_dir(parent).is_err() {
            break;
        }
    }
    Ok(())
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let temporary = path.with_extension("json.new");
    fs::write(&temporary, serde_json::to_vec_pretty(value).unwrap())?;
    fs::rename(temporary, path)?;
    Ok(())
}

/// Place d'un fichier dans la liste. Les listes de fichiers à traiter sont triées, comme l'archive.
type Index = usize;

/// Garde les fichiers pour lesquels `keep` est vrai. Lit sur plusieurs fils : c'est le disque qui fait attendre.
fn select(indexes: &[Index], keep: impl Fn(Index) -> bool + Sync) -> Vec<Index> {
    let kept = Mutex::new(Vec::new());
    let _ = in_parallel(indexes.len(), |position| {
        if keep(indexes[position]) {
            kept.lock().unwrap().push(indexes[position]);
        }
        Ok(())
    });
    let mut kept = kept.into_inner().unwrap();
    kept.sort_unstable();
    kept
}

fn has_size(client: &Path, file: &GameFile) -> bool {
    fs::metadata(client.join(&file.path)).is_ok_and(|m| m.is_file() && m.len() == file.size)
}

fn is_intact(client: &Path, file: &GameFile) -> bool {
    has_size(client, file)
        && fs::read(client.join(&file.path)).is_ok_and(|data| sha256(&data) == file.sha256)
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

/// Extrait à côté, puis renomme : un composant préparé n'est jamais à moitié là.
fn unpack(archive: &[u8], update: &Path, target: &Path) -> Result<()> {
    let temporary = update.join("unpacking");
    if temporary.exists() {
        fs::remove_dir_all(&temporary)?;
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
