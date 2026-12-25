//! L'installation contre un vrai petit serveur HTTP, qui sait aussi couper la connexion ou abîmer un fichier.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use base64::{engine::general_purpose::STANDARD, Engine};
use flate2::{write::GzEncoder, Compression};
use minisign::{KeyAlgorithm, KeyPair};
use serde_json::json;
use tempfile::TempDir;

use super::*;

const PLATFORM: &str = "test-platform";

#[derive(Default)]
struct Site {
    files: Mutex<HashMap<String, Vec<u8>>>,
    /// Chaque requête : chemin et début demandé.
    requests: Mutex<Vec<(String, u64)>>,
    /// Coupe la prochaine archive après ce nombre d'octets.
    cut_archive_after: Mutex<Option<usize>>,
    /// Fichiers dont la prochaine réponse est abîmée.
    damaged: Mutex<HashSet<String>>,
    no_range: AtomicBool,
}

impl Site {
    fn answer(&self, stream: TcpStream) -> io::Result<()> {
        let mut lines = BufReader::new(stream.try_clone()?).lines();
        let request = lines.next().unwrap_or(Ok(String::new()))?;
        let mut start = 0;
        for line in lines {
            let line = line?.to_lowercase();
            if line.is_empty() {
                break;
            }
            if let Some(range) = line.strip_prefix("range: bytes=") {
                start = range.trim_end_matches('-').parse().unwrap();
            }
        }
        let path = request.split(' ').nth(1).unwrap_or_default();
        let path = path.replace("%20", " ");
        self.requests.lock().unwrap().push((path.clone(), start));

        let mut stream = stream;
        let Some(mut body) = self.files.lock().unwrap().get(&path).cloned() else {
            return write!(
                stream,
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
        };
        if self.damaged.lock().unwrap().remove(&path) {
            body[0] ^= 1;
        }
        let partial = start > 0 && !self.no_range.load(Ordering::Relaxed);
        if partial {
            body.drain(..start as usize);
        }
        let status = if partial {
            "206 Partial Content"
        } else {
            "200 OK"
        };
        write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )?;
        if path.ends_with("client.tar") {
            if let Some(length) = self.cut_archive_after.lock().unwrap().take() {
                body.truncate(length);
            }
        }
        stream.write_all(&body)
    }

    fn count(&self, path: &str) -> usize {
        let requests = self.requests.lock().unwrap();
        requests.iter().filter(|(p, _)| p == path).count()
    }

    fn archive_starts(&self) -> Vec<u64> {
        let requests = self.requests.lock().unwrap();
        requests
            .iter()
            .filter(|(path, _)| path == "/game/client.tar")
            .map(|(_, start)| *start)
            .collect()
    }
}

struct Game {
    site: Arc<Site>,
    key: KeyPair,
    source: Source,
    files: Vec<(String, Vec<u8>)>,
    folder: TempDir,
}

impl Game {
    fn new(count: usize) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/game/", listener.local_addr().unwrap());
        let site = Arc::new(Site::default());
        let server = site.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let site = server.clone();
                thread::spawn(move || site.answer(stream));
            }
        });
        let key = KeyPair::generate_unencrypted_keypair(KeyAlgorithm::Ed25519).unwrap();
        let public_key = STANDARD.encode(key.pk.to_box().unwrap().to_string());
        let mut source = Source::new(&base, &public_key, PLATFORM).unwrap();
        // Les tests tournent sur la machine : aucun proxy.
        source.http = Http::builder().no_proxy().build().unwrap();
        let files = (0..count)
            .map(|i| {
                let content = format!("content {i} ").repeat(i % 90 + 1).into_bytes();
                (format!("data/my file {i:04}.swf"), content)
            })
            .collect();
        let game = Self {
            site,
            key,
            source,
            files,
            folder: TempDir::new().unwrap(),
        };
        game.publish("1.0.1");
        game
    }

    fn publish(&self, version: &str) {
        let mut site = self.site.files.lock().unwrap();
        let mut add = |url: &str, data: Vec<u8>| {
            let entry = json!({ "url": url, "size": data.len(), "sha256": sha256(&data) });
            site.insert(format!("/game/{url}"), data);
            entry
        };
        let mut list = String::new();
        let mut archive = tar::Builder::new(Vec::new());
        for (path, content) in &self.files {
            list += &format!("{} {} {path}\n", sha256(content), content.len());
            append(&mut archive, path, content);
        }
        let ruffle = component(&format!("ruffle {version}"));
        let relay = component(&format!("relay {version}"));
        let manifest = json!({
            "format": 1,
            "version": version,
            "client": {
                "list": add("files.txt", list.into_bytes()),
                "files": self.files.len(),
                "totalSize": self.files.iter().map(|(_, c)| c.len()).sum::<usize>(),
                "archive": "client.tar",
                "filesUrl": "../client/",
                "config": add("config.xml", b"<config/>".to_vec()),
            },
            "platforms": { PLATFORM: {
                "ruffle": add("ruffle.tar.gz", ruffle),
                "relay": add("relay.tar.gz", relay),
            } },
        });
        let manifest = manifest.to_string().into_bytes();
        let signature = minisign::sign(None, &self.key.sk, manifest.as_slice(), None, None);
        let signature = STANDARD.encode(signature.unwrap().to_string());
        add("manifest.json", manifest);
        add("manifest.json.sig", signature.into_bytes());
        add("client.tar", archive.into_inner().unwrap());
        for (path, content) in &self.files {
            site.insert(format!("/client/{path}"), content.clone());
        }
    }

    fn install(&self) -> Result<Installed> {
        install(&self.source, self.folder.path(), &|_| {})
    }

    fn assert_complete(&self) {
        for (path, content) in &self.files {
            let installed = fs::read(self.folder.path().join("client").join(path)).unwrap();
            assert!(installed == *content, "{path}");
        }
        for file in ["client/config.xml", "ruffle/bin/run", "relay/bin/run"] {
            assert!(self.folder.path().join(file).is_file(), "{file}");
        }
    }
}

fn append<W: Write>(archive: &mut tar::Builder<W>, path: &str, content: &[u8]) {
    let mut header = tar::Header::new_ustar();
    header.set_size(content.len() as u64);
    header.set_mode(0o755);
    archive.append_data(&mut header, path, content).unwrap();
}

fn component(content: &str) -> Vec<u8> {
    let mut archive = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    append(&mut archive, "bin/run", content.as_bytes());
    archive.into_inner().unwrap().finish().unwrap()
}

#[test]
fn installs_everything_and_reports_progress() {
    let game = Game::new(400);
    let last = Mutex::new(Progress::default());
    let installed = install(&game.source, game.folder.path(), &|progress| {
        let mut last = last.lock().unwrap();
        if progress.done >= last.done {
            *last = progress;
        }
    })
    .unwrap();

    game.assert_complete();
    assert_eq!(installed.version, "1.0.1");
    assert_eq!(Installed::read(game.folder.path()), Some(installed));
    let last = *last.lock().unwrap();
    assert!(last.total > 0);
    assert_eq!(last.done, last.total);
    // Tout est passé par l'archive.
    assert_eq!(game.site.archive_starts(), [0]);
    assert_eq!(game.site.count("/client/data/my file 0000.swf"), 0);
}

#[test]
fn resumes_the_archive_where_it_was_cut() {
    let game = Game::new(600);
    *game.site.cut_archive_after.lock().unwrap() = Some(100_000);
    game.install().unwrap();
    game.assert_complete();
    let starts = game.site.archive_starts();
    assert_eq!(starts.len(), 2);
    assert!(starts[1] > 90_000 && starts[1] <= 100_000, "{starts:?}");
}

#[test]
fn restarts_the_archive_when_the_server_cannot_resume() {
    let game = Game::new(600);
    game.site.no_range.store(true, Ordering::Relaxed);
    *game.site.cut_archive_after.lock().unwrap() = Some(100_000);
    game.install().unwrap();
    game.assert_complete();
}

#[test]
fn a_new_run_only_downloads_what_is_missing_or_damaged() {
    let game = Game::new(400);
    game.install().unwrap();
    let client = game.folder.path().join("client");
    let damaged = client.join(&game.files[7].0);
    let mut content = fs::read(&damaged).unwrap();
    content[0] ^= 1;
    fs::write(damaged, content).unwrap();
    fs::remove_file(client.join(&game.files[9].0)).unwrap();
    game.site.requests.lock().unwrap().clear();

    game.install().unwrap();
    game.assert_complete();
    let requests = game.site.requests.lock().unwrap();
    let mut client: Vec<&str> = requests
        .iter()
        .map(|(path, _)| path.as_str())
        .filter(|path| path.starts_with("/client/"))
        .collect();
    client.sort_unstable();
    assert_eq!(
        client,
        [
            "/client/data/my file 0007.swf",
            "/client/data/my file 0009.swf"
        ]
    );
    assert!(!requests.iter().any(|(path, _)| path.contains(".tar")));
}

#[test]
fn downloads_again_a_file_damaged_on_the_way() {
    let game = Game::new(3);
    let damaged = "/client/data/my file 0001.swf";
    game.site.damaged.lock().unwrap().insert(damaged.into());
    game.install().unwrap();
    game.assert_complete();
    assert_eq!(game.site.count(damaged), 2);
}

#[test]
fn moves_on_to_a_version_published_meanwhile() {
    let mut game = Game::new(3);
    let old = game.source.manifest().unwrap();
    game.files.push(("new.swf".into(), b"new".to_vec()));
    game.publish("1.0.2");
    // L'ancienne liste n'est plus servie : cette version ne peut plus être installée.
    let result = install_version(&game.source, &old, game.folder.path(), &|_| {});
    assert!(matches!(result, Err(Error::Content(_))));
    assert_eq!(game.install().unwrap().version, "1.0.2");
    game.assert_complete();
}

#[test]
fn installs_nothing_signed_by_someone_else() {
    let mut game = Game::new(3);
    game.key = KeyPair::generate_unencrypted_keypair(KeyAlgorithm::Ed25519).unwrap();
    game.publish("6.6.6");
    assert!(matches!(game.install(), Err(Error::Signature(_))));
    assert!(!game.folder.path().join("client").exists());
    assert!(!game.folder.path().join("ruffle").exists());
}

#[test]
fn refuses_a_folder_used_by_another_uplauncher() {
    let game = Game::new(3);
    let state = game.folder.path().join(STATE_DIRECTORY);
    fs::create_dir_all(&state).unwrap();
    let lock = File::create(state.join("lock")).unwrap();
    lock.lock().unwrap();
    assert!(matches!(game.install(), Err(Error::Busy)));
}

#[test]
fn announces_the_space_before_downloading() {
    let game = Game::new(3);
    let mut manifest = game.source.manifest().unwrap();
    let directory = game.folder.path().join("not/created/yet");
    let space = game.source.space(&manifest, &directory).unwrap();
    assert!(space.needed > space.download && space.available > 0);
    assert!(!directory.exists());

    manifest
        .platforms_mut()
        .get_mut(PLATFORM)
        .unwrap()
        .ruffle
        .size = u64::MAX / 8;
    let result = install_version(&game.source, &manifest, game.folder.path(), &|_| {});
    assert!(matches!(result, Err(Error::DiskFull { .. })));
    assert_eq!(game.site.count("/game/ruffle.tar.gz"), 0);
}

#[test]
fn never_mixes_the_game_with_other_files() {
    let folder = TempDir::new().unwrap();
    let chosen = folder.path();
    assert_eq!(target_directory(chosen).unwrap(), chosen);
    fs::write(chosen.join("holidays.jpg"), "x").unwrap();
    let inside = chosen.join("Alaxar");
    assert_eq!(target_directory(chosen).unwrap(), inside);
    fs::create_dir(&inside).unwrap();
    fs::write(inside.join("notes.txt"), "x").unwrap();
    assert!(matches!(target_directory(chosen), Err(Error::NotEmpty)));
    // Une installation commencée se reconnaît.
    fs::create_dir(inside.join(STATE_DIRECTORY)).unwrap();
    assert_eq!(target_directory(chosen).unwrap(), inside);
}

/// Contre le vrai site, à lancer à la main : cargo test -- --ignored production
#[test]
#[ignore]
fn production_installs() {
    let config: serde_json::Value =
        serde_json::from_str(include_str!("../../tauri.conf.json")).unwrap();
    let source = Source::new(
        config["plugins"]["game"]["url"].as_str().unwrap(),
        config["plugins"]["updater"]["pubkey"].as_str().unwrap(),
        "linux-x86_64",
    )
    .unwrap();
    let folder = TempDir::new().unwrap();
    let installed = install(&source, folder.path(), &|_| {}).unwrap();
    assert!(!installed.version.is_empty());
    assert!(folder.path().join("client/loader.swf").is_file());
}
