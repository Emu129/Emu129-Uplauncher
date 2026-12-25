//! Connexion du joueur. Avant d'ouvrir le jeu, on demande au site un jeton à usage unique : le client l'envoie au
//! serveur à la place du mot de passe et arrive sur la liste des personnages.
//!
//! Avec le mot de passe du jeu ou avec Authelia, on reçoit un premier jeton, échangé aussitôt contre une clé qui en
//! donne un nouveau à chaque fenêtre. « Rester connecté » garde cette clé dans le coffre du système, sinon elle reste
//! en mémoire. Rien de tout cela, ni le mot de passe, ne va dans un fichier ou dans le journal.

mod browser;
mod vault;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use reqwest::blocking::{Client, RequestBuilder, Response};
use reqwest::header::{AUTHORIZATION, COOKIE, SET_COOKIE};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_opener::OpenerExt;

const SESSION_COOKIE: &str = "emu129_session";
/// Annuler la clé en fermant l'Uplauncher ne doit pas faire attendre le joueur.
const EXIT_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum LoginProblem {
    InvalidCredentials,
    Banned,
    TooManyAttempts,
    Expired,
    BrowserTimeout,
    CannotOpenBrowser,
    Unreachable,
    CannotRemember,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum LoginStep {
    #[default]
    LoggedOut,
    LoggingIn,
    WaitingForBrowser,
    LoggedIn,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountStatus {
    step: LoginStep,
    username: Option<String>,
    problem: Option<LoginProblem>,
    /// Texte du bouton Authelia, si le serveur la propose.
    authelia_label: Option<String>,
}

/// Ce que le client du jeu envoie pour entrer.
#[derive(Clone, PartialEq, Deserialize)]
pub struct Credentials {
    pub username: String,
    pub token: String,
}

struct Login {
    account: vault::Saved,
    remembered: bool,
}

#[derive(Default)]
pub struct AccountState {
    login: Mutex<Option<Login>>,
    status: Mutex<AccountStatus>,
    cancelled: Arc<AtomicBool>,
}

#[tauri::command]
pub fn account_status(state: State<'_, AccountState>) -> AccountStatus {
    state.status.lock().unwrap().clone()
}

#[tauri::command]
pub fn login(app: AppHandle, username: String, password: String, remember: bool) {
    start(&app, LoginStep::LoggingIn, remember, move |app| {
        let site = Site::new(app);
        let session = site.open_session(username.trim(), &password)?;
        let credentials = site.play_token_of_session(&session);
        site.close_session(&session);
        credentials
    });
}

#[tauri::command]
pub fn login_with_authelia(app: AppHandle, remember: bool) {
    start(&app, LoginStep::WaitingForBrowser, remember, ask_browser);
}

/// Abandonne l'attente du navigateur.
#[tauri::command]
pub fn cancel_login(state: State<'_, AccountState>) {
    state.cancelled.store(true, Ordering::Relaxed);
}

#[tauri::command]
pub fn logout(app: AppHandle) {
    let login = app.state::<AccountState>().login.lock().unwrap().take();
    publish(&app, LoginStep::LoggedOut, None);
    if let Some(login) = login {
        thread::spawn(move || {
            if login.remembered {
                vault::clear();
            }
            Site::new(&app).forget(&login.account.key);
        });
    }
}

/// Au lancement : la connexion gardée, et le bouton Authelia si le serveur la propose.
pub fn restore(app: &AppHandle) {
    if let Some(account) = vault::load() {
        log::info!("Still logged in as {}", account.username);
        let login = Login {
            account,
            remembered: true,
        };
        *app.state::<AccountState>().login.lock().unwrap() = Some(login);
        publish(app, LoginStep::LoggedIn, None);
    }
    let label = Site::new(app).authelia_label();
    let state = app.state::<AccountState>();
    let status = {
        let mut status = state.status.lock().unwrap();
        status.authelia_label = label;
        status.clone()
    };
    emit(app, status);
}

/// À la fermeture : une clé qu'on ne garde pas ne doit plus rien ouvrir.
pub fn stop(app: &AppHandle) {
    let login = app.state::<AccountState>().login.lock().unwrap().take();
    if let Some(login) = login.filter(|login| !login.remembered) {
        Site::new(app).forget(&login.account.key);
    }
}

/// De quoi entrer en jeu avec le compte connecté. None s'il n'y en a pas, ou plus : la page redemande la connexion.
pub fn credentials(app: &AppHandle) -> Option<Credentials> {
    let state = app.state::<AccountState>();
    let key = state.login.lock().unwrap().as_ref()?.account.key.clone();
    match Site::new(app).play_token(&key) {
        Ok(credentials) => {
            publish(app, LoginStep::LoggedIn, None);
            Some(credentials)
        }
        Err(problem) => {
            log::warn!("No play token: {problem:?}");
            // Serveur muet : la connexion est peut-être encore bonne, on la garde.
            let step = if problem == Some(LoginProblem::Expired) {
                *state.login.lock().unwrap() = None;
                vault::clear();
                LoginStep::LoggedOut
            } else {
                LoginStep::LoggedIn
            };
            publish(app, step, problem);
            None
        }
    }
}

/// Un abandon par le joueur n'est pas un problème à afficher : None.
type Attempt<T> = Result<T, Option<LoginProblem>>;

fn start(
    app: &AppHandle,
    step: LoginStep,
    remember: bool,
    attempt: impl FnOnce(&AppHandle) -> Attempt<Credentials> + Send + 'static,
) {
    {
        let state = app.state::<AccountState>();
        let mut status = state.status.lock().unwrap();
        // Une seule connexion à la fois, même si un bouton est cliqué deux fois.
        if matches!(
            status.step,
            LoginStep::LoggingIn | LoginStep::WaitingForBrowser
        ) {
            return;
        }
        status.step = step;
    }
    publish(app, step, None);
    let app = app.clone();
    thread::spawn(move || {
        let account = attempt(&app).and_then(|credentials| Site::new(&app).remember(&credentials));
        match account {
            Ok(account) => {
                log::info!("Logged in as {}", account.username);
                let remembered = remember && save(&account);
                *app.state::<AccountState>().login.lock().unwrap() = Some(Login {
                    account,
                    remembered,
                });
                let problem = (remember && !remembered).then_some(LoginProblem::CannotRemember);
                publish(&app, LoginStep::LoggedIn, problem);
            }
            Err(problem) => {
                log::warn!("Not logged in: {problem:?}");
                publish(&app, LoginStep::LoggedOut, problem);
            }
        }
    });
}

fn save(account: &vault::Saved) -> bool {
    match vault::save(account) {
        Ok(()) => true,
        Err(error) => {
            log::warn!("Login not kept: {error}");
            false
        }
    }
}

fn ask_browser(app: &AppHandle) -> Attempt<Credentials> {
    let cancelled = app.state::<AccountState>().cancelled.clone();
    cancelled.store(false, Ordering::Relaxed);
    let callback = browser::Callback::open().map_err(|error| {
        log::error!("Cannot listen for the browser: {error}");
        Some(LoginProblem::CannotOpenBrowser)
    })?;
    let url = callback.login_url(&crate::game::server(app));
    app.opener().open_url(url, None::<&str>).map_err(|error| {
        log::error!("Cannot open the browser: {error}");
        Some(LoginProblem::CannotOpenBrowser)
    })?;
    let credentials = callback.wait(&cancelled)?;
    crate::show_window(app);
    Ok(credentials)
}

fn publish(app: &AppHandle, step: LoginStep, problem: Option<LoginProblem>) {
    let state = app.state::<AccountState>();
    let username = state
        .login
        .lock()
        .unwrap()
        .as_ref()
        .map(|login| login.account.username.clone());
    let status = {
        let mut status = state.status.lock().unwrap();
        status.step = step;
        status.username = username;
        status.problem = problem;
        status.clone()
    };
    emit(app, status);
}

fn emit(app: &AppHandle, status: AccountStatus) {
    if let Err(error) = app.emit("account-status", status) {
        log::warn!("Status not sent to the window: {error}");
    }
}

/// L'API des comptes du site.
struct Site {
    http: Client,
    server: String,
}

impl Site {
    fn new(app: &AppHandle) -> Self {
        Self::at(crate::game::server(app))
    }

    fn at(server: String) -> Self {
        Self {
            http: crate::game::http_client(),
            server,
        }
    }

    fn open_session(&self, username: &str, password: &str) -> Attempt<String> {
        let body = serde_json::json!({ "username": username, "password": password });
        let response = self
            .http
            .post(format!("{}/api/session", self.server))
            .header("Content-Type", "application/json")
            .body(body.to_string())
            .send()
            .map_err(unreachable)?;
        let response = check(response, LoginProblem::InvalidCredentials)?;
        session_cookie(&response).ok_or(Some(LoginProblem::Unreachable))
    }

    fn play_token_of_session(&self, session: &str) -> Attempt<Credentials> {
        let request = self
            .http
            .post(format!("{}/api/session/play-token", self.server))
            .header(COOKIE, format!("{SESSION_COOKIE}={session}"));
        self.read_play_token(request)
    }

    /// Échange un jeton de jeu contre la clé qui en donnera d'autres.
    fn remember(&self, credentials: &Credentials) -> Attempt<vault::Saved> {
        let body =
            serde_json::json!({ "username": credentials.username, "token": credentials.token });
        let response = self
            .http
            .post(format!("{}/api/launcher/login", self.server))
            .header("Content-Type", "application/json")
            .body(body.to_string())
            .send()
            .map_err(unreachable)?;
        parse(check(response, LoginProblem::Expired)?)
    }

    fn play_token(&self, key: &str) -> Attempt<Credentials> {
        let request = self
            .http
            .post(format!("{}/api/launcher/play-token", self.server))
            .header(AUTHORIZATION, format!("Bearer {key}"));
        self.read_play_token(request)
    }

    fn read_play_token(&self, request: RequestBuilder) -> Attempt<Credentials> {
        let response = request.send().map_err(unreachable)?;
        let credentials: Credentials = parse(check(response, LoginProblem::Expired)?)?;
        if !browser::is_valid(&credentials.username, &credentials.token) {
            return Err(Some(LoginProblem::Unreachable));
        }
        Ok(credentials)
    }

    fn forget(&self, key: &str) {
        let _ = self
            .http
            .delete(format!("{}/api/launcher/login", self.server))
            .header(AUTHORIZATION, format!("Bearer {key}"))
            .timeout(EXIT_TIMEOUT)
            .send();
    }

    fn close_session(&self, session: &str) {
        let _ = self
            .http
            .delete(format!("{}/api/session", self.server))
            .header(COOKIE, format!("{SESSION_COOKIE}={session}"))
            .send();
    }

    fn authelia_label(&self) -> Option<String> {
        #[derive(Deserialize)]
        struct Settings {
            enabled: bool,
            label: Option<String>,
        }
        let response = self
            .http
            .get(format!("{}/api/oidc", self.server))
            .send()
            .ok()?;
        let settings: Settings = parse(response.error_for_status().ok()?).ok()?;
        settings.enabled.then(|| {
            settings
                .label
                .unwrap_or_else(|| "Se connecter avec Authelia".into())
        })
    }
}

fn check(response: Response, unauthorized: LoginProblem) -> Attempt<Response> {
    match response.status() {
        status if status.is_success() => Ok(response),
        StatusCode::UNAUTHORIZED => Err(Some(unauthorized)),
        StatusCode::FORBIDDEN => Err(Some(LoginProblem::Banned)),
        StatusCode::TOO_MANY_REQUESTS => Err(Some(LoginProblem::TooManyAttempts)),
        status => {
            log::error!("The site answered {status}");
            Err(Some(LoginProblem::Unreachable))
        }
    }
}

fn parse<T: serde::de::DeserializeOwned>(response: Response) -> Attempt<T> {
    let body = response.bytes().map_err(unreachable)?;
    // Sans le contenu de la réponse dans le journal : il peut porter un jeton.
    serde_json::from_slice(&body).map_err(|_| {
        log::error!("Unexpected answer from the site");
        Some(LoginProblem::Unreachable)
    })
}

fn unreachable(error: reqwest::Error) -> Option<LoginProblem> {
    log::error!("The site does not answer: {error}");
    Some(LoginProblem::Unreachable)
}

fn session_cookie(response: &Response) -> Option<String> {
    response
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|cookie| cookie.to_str().ok()?.split(';').next()?.split_once('='))
        .find(|(name, value)| *name == SESSION_COOKIE && !value.is_empty())
        .map(|(_, value)| value.to_string())
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use super::*;

    /// Répond une fois, puis rend la requête reçue.
    fn site(answer: &'static str) -> (Site, thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut site = Site::at(format!("http://{}", listener.local_addr().unwrap()));
        site.http = Client::builder().no_proxy().build().unwrap();
        let request = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_millis(300)))
                .unwrap();
            let mut request = Vec::new();
            let _ = stream.read_to_end(&mut request);
            let answer = answer.replace("\n", "\r\n");
            stream.write_all(answer.as_bytes()).unwrap();
            String::from_utf8(request).unwrap()
        });
        (site, request)
    }

    #[test]
    fn opens_a_session_with_the_game_password() {
        let (site, request) = site(
            "HTTP/1.1 200 OK\nSet-Cookie: emu129_session=; Path=/api; Max-Age=0\n\
             Set-Cookie: emu129_session=abc123; Path=/; HttpOnly\nConnection: close\n\n\
             {\"id\":1,\"username\":\"Player\"}",
        );
        let session = site.open_session("player", "se\"cret").ok().unwrap();
        assert_eq!(session, "abc123");
        let request = request.join().unwrap();
        assert!(request.starts_with("POST /api/session "));
        assert!(request.contains(r#""password":"se\"cret""#));
    }

    #[test]
    fn explains_why_the_login_is_refused() {
        for (answer, problem) in [
            ("401 Unauthorized", LoginProblem::InvalidCredentials),
            ("403 Forbidden", LoginProblem::Banned),
            ("429 Too Many Requests", LoginProblem::TooManyAttempts),
            ("502 Bad Gateway", LoginProblem::Unreachable),
        ] {
            let answer = format!("HTTP/1.1 {answer}\nConnection: close\n\n{{}}");
            let (site, _) = site(Box::leak(answer.into_boxed_str()));
            assert_eq!(site.open_session("a", "b").err(), Some(Some(problem)));
        }
    }

    #[test]
    fn exchanges_the_first_play_token_for_a_key() {
        let (site, request) = site(
            "HTTP/1.1 200 OK\nConnection: close\n\n{\"username\":\"player\",\"key\":\"longkey\"}",
        );
        let credentials = Credentials {
            username: "Player".into(),
            token: "~abcdefgh12".into(),
        };
        let account = site.remember(&credentials).ok().unwrap();
        assert_eq!(account.username, "player");
        assert_eq!(account.key, "longkey");
        let request = request.join().unwrap();
        assert!(request.starts_with("POST /api/launcher/login "));
        assert!(request.contains(r#""token":"~abcdefgh12""#));
    }

    #[test]
    fn gets_a_play_token_with_the_key() {
        let (site, request) = site(
            "HTTP/1.1 200 OK\nConnection: close\n\n{\"username\":\"player\",\"token\":\"~abcdefgh12\"}",
        );
        let credentials = site.play_token("abc123").ok().unwrap();
        assert_eq!(credentials.token, "~abcdefgh12");
        let request = request.join().unwrap().to_lowercase();
        assert!(request.starts_with("post /api/launcher/play-token "));
        assert!(request.contains("authorization: bearer abc123"));
    }

    #[test]
    fn asks_to_log_in_again_when_the_key_is_gone() {
        let (site, _) = site("HTTP/1.1 401 Unauthorized\nConnection: close\n\n{}");
        let problem = site.play_token("old").err();
        assert_eq!(problem, Some(Some(LoginProblem::Expired)));
    }
}
