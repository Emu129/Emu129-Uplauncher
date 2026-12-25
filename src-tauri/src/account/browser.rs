//! Retour du navigateur après une connexion par Authelia. La page /desktop-login/ du site renvoie le nom du compte et
//! un jeton sur 127.0.0.1, avec le `state` tiré au hasard ici : personne d'autre ne peut nous connecter à son compte.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use reqwest::Url;

use super::{Attempt, Credentials, LoginProblem};

const WAIT: Duration = Duration::from_secs(5 * 60);
const POLL_INTERVAL: Duration = Duration::from_millis(100);
const MAX_REQUEST: u64 = 16_384;

pub struct Callback {
    listener: TcpListener,
    state: String,
}

impl Callback {
    pub fn open() -> io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let mut random = [0; 24];
        getrandom::fill(&mut random).map_err(io::Error::other)?;
        Ok(Self {
            listener,
            state: URL_SAFE_NO_PAD.encode(random),
        })
    }

    pub fn login_url(&self, server: &str) -> String {
        let port = self.listener.local_addr().map_or(0, |a| a.port());
        format!("{server}/desktop-login/?port={port}&state={}", self.state)
    }

    pub fn wait(&self, cancelled: &AtomicBool) -> Attempt<Credentials> {
        let deadline = Instant::now() + WAIT;
        while !cancelled.load(Ordering::Relaxed) {
            if Instant::now() > deadline {
                return Err(Some(LoginProblem::BrowserTimeout));
            }
            match self.listener.accept() {
                Ok((stream, _)) => match self.answer(stream) {
                    Ok(Some(credentials)) => return Ok(credentials),
                    Ok(None) => {}
                    Err(error) => log::warn!("Request from the browser lost: {error}"),
                },
                Err(_) => thread::sleep(POLL_INTERVAL),
            }
        }
        Err(None)
    }

    fn answer(&self, mut stream: TcpStream) -> io::Result<Option<Credentials>> {
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;
        let mut request = String::new();
        // Les en-têtes sont lus jusqu'au bout, sinon le navigateur verrait une connexion coupée.
        let mut lines = BufReader::new(stream.try_clone()?.take(MAX_REQUEST));
        lines.read_line(&mut request)?;
        let mut header = String::new();
        while lines.read_line(&mut header)? > 2 {
            header.clear();
        }
        let credentials = self.read(&request);
        let (status, text) = match credentials {
            Some(_) => (
                "200 OK",
                "Connexion réussie : retourne dans l'Uplauncher. Tu peux fermer cet onglet.",
            ),
            None => (
                "400 Bad Request",
                "Lien de connexion invalide ou déjà utilisé : recommence depuis l'Uplauncher.",
            ),
        };
        let page = format!(
            "<!DOCTYPE html><html lang=\"fr\"><head><meta charset=\"utf-8\"><title>Alaxar</title></head>\
             <body style=\"font-family:sans-serif;margin:3em\"><p>{text}</p></body></html>"
        );
        write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
             Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n{page}",
            page.len()
        )?;
        Ok(credentials)
    }

    /// « GET /callback?state=…&username=…&token=… HTTP/1.1 »
    fn read(&self, request: &str) -> Option<Credentials> {
        let path = request.strip_prefix("GET ")?.split(' ').next()?;
        let url = Url::parse("http://127.0.0.1").ok()?.join(path).ok()?;
        let value = |name: &str| {
            url.query_pairs()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.into_owned())
        };
        let (username, token) = (value("username")?, value("token")?);
        (url.path() == "/callback" && value("state")? == self.state && is_valid(&username, &token))
            .then_some(Credentials { username, token })
    }
}

/// Ces valeurs deviennent des options de Ruffle : rien d'autre qu'un nom de compte et un jeton ne doit passer.
pub fn is_valid(username: &str, token: &str) -> bool {
    let is_word = |text: &str| {
        text.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    };
    (1..=32).contains(&username.len())
        && is_word(username)
        && token
            .strip_prefix('~')
            .is_some_and(|token| (8..=64).contains(&token.len()) && is_word(token))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(port: u16, path: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(stream, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        answer
    }

    #[test]
    fn receives_the_account_from_the_browser() {
        let callback = Callback::open().unwrap();
        let port = callback.listener.local_addr().unwrap().port();
        let state = callback.state.clone();
        let url = callback.login_url("https://example.org");
        assert_eq!(
            url,
            format!("https://example.org/desktop-login/?port={port}&state={state}")
        );
        let browser = thread::spawn(move || {
            // Ni l'icône que le navigateur demande de lui-même, ni un lien forgé ne connectent.
            assert!(get(port, "/favicon.ico").starts_with("HTTP/1.1 400"));
            let forged = "/callback?state=guess&username=thief&token=~abcdefgh";
            assert!(get(port, forged).starts_with("HTTP/1.1 400"));
            let path = format!("/callback?state={state}&username=player&token=~abcdefgh");
            get(port, &path)
        });
        let credentials = callback.wait(&AtomicBool::new(false)).ok().unwrap();
        assert_eq!(credentials.username, "player");
        assert_eq!(credentials.token, "~abcdefgh");
        assert!(browser.join().unwrap().starts_with("HTTP/1.1 200"));
    }

    #[test]
    fn stops_waiting_when_cancelled() {
        let callback = Callback::open().unwrap();
        assert_eq!(callback.wait(&AtomicBool::new(true)).err(), Some(None));
    }

    #[test]
    fn refuses_values_that_are_not_an_account_and_a_token() {
        assert!(is_valid("My_name-1", "~abcdefgh"));
        for (username, token) in [
            ("", "~abcdefgh"),
            ("a b", "~abcdefgh"),
            ("é", "~abcdefgh"),
            ("a", "abcdefgh"),
            ("a", "~short"),
            ("a", "~abc defgh"),
        ] {
            assert!(!is_valid(username, token), "{username} {token}");
        }
    }
}
