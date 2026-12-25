//! Connexion du joueur. Avant d'ouvrir le jeu, on demande au site un jeton à usage unique : le client l'envoie au
//! serveur à la place du mot de passe et arrive sur la liste des personnages.
//!
//! Avec le mot de passe du jeu, le site ouvre une session, gardée en mémoire seulement : elle donne un jeton à chaque
//! fenêtre. Avec Authelia, la session reste dans le navigateur, qui nous ramène le jeton. Le mot de passe et les
//! jetons ne vont jamais dans un fichier ni dans le journal.

mod browser;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use reqwest::blocking::{Client, Response};
use reqwest::header::{COOKIE, SET_COOKIE};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_opener::OpenerExt;

const SESSION_COOKIE: &str = "emu129_session";
/// Un jeton vaut 5 minutes sur le serveur. On garde le temps que le jeu se charge.
const TOKEN_LIFETIME: Duration = Duration::from_secs(3 * 60);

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
#[derive(Clone, PartialEq)]
pub struct Credentials {
    pub username: String,
    pub token: String,
}

enum Login {
    Password {
        username: String,
        session: String,
    },
    Authelia {
        username: String,
        token: Option<(String, Instant)>,
    },
}

impl Login {
    fn username(&self) -> &str {
        match self {
            Self::Password { username, .. } | Self::Authelia { username, .. } => username,
        }
    }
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
pub fn login(app: AppHandle, username: String, password: String) {
    start(&app, LoginStep::LoggingIn, move |app| {
        let session = Site::new(app).open_session(username.trim(), &password)?;
        Ok(Login::Password {
            username: session.0,
            session: session.1,
        })
    });
}

#[tauri::command]
pub fn login_with_authelia(app: AppHandle) {
    start(&app, LoginStep::WaitingForBrowser, |app| {
        let credentials = ask_browser(app)?;
        Ok(Login::Authelia {
            username: credentials.username,
            token: Some((credentials.token, Instant::now())),
        })
    });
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
    if let Some(Login::Password { session, .. }) = login {
        thread::spawn(move || Site::new(&app).close_session(&session));
    }
}

/// Demande au serveur s'il propose Authelia. Sans réponse, le bouton n'apparaît pas.
pub fn load_options(app: &AppHandle) {
    let label = Site::new(app).authelia_label();
    let state = app.state::<AccountState>();
    let status = {
        let mut status = state.status.lock().unwrap();
        status.authelia_label = label;
        status.clone()
    };
    emit(app, status);
}

/// De quoi entrer en jeu avec le compte connecté. None s'il n'y en a pas, ou plus : la page redemande la connexion.
pub fn credentials(app: &AppHandle) -> Option<Credentials> {
    let state = app.state::<AccountState>();
    let result = {
        let mut login = state.login.lock().unwrap();
        match login.as_mut()? {
            Login::Password { session, .. } => {
                let session = session.clone();
                drop(login);
                Site::new(app).play_token(&session)
            }
            Login::Authelia { username, token } => match token.take() {
                Some((token, received)) if received.elapsed() < TOKEN_LIFETIME => Ok(Credentials {
                    username: username.clone(),
                    token,
                }),
                // Jeton déjà utilisé : le navigateur en redonne un, sans rien demander s'il est encore connecté.
                _ => {
                    drop(login);
                    publish(app, LoginStep::WaitingForBrowser, None);
                    ask_browser(app)
                }
            },
        }
    };
    match result {
        Ok(credentials) => {
            // Le joueur a pu changer de compte dans son navigateur.
            if let Some(Login::Authelia { username, .. }) = state.login.lock().unwrap().as_mut() {
                username.clone_from(&credentials.username);
            }
            publish(app, LoginStep::LoggedIn, None);
            Some(credentials)
        }
        Err(problem) => {
            log::warn!("No play token: {problem:?}");
            // Serveur muet : la session est peut-être encore bonne, on la garde.
            let step = if problem == Some(LoginProblem::Expired) {
                *state.login.lock().unwrap() = None;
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
    attempt: impl FnOnce(&AppHandle) -> Attempt<Login> + Send + 'static,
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
    thread::spawn(move || match attempt(&app) {
        Ok(login) => {
            log::info!("Logged in as {}", login.username());
            *app.state::<AccountState>().login.lock().unwrap() = Some(login);
            publish(&app, LoginStep::LoggedIn, None);
        }
        Err(problem) => {
            log::warn!("Not logged in: {problem:?}");
            publish(&app, LoginStep::LoggedOut, problem);
        }
    });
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
        .map(|login| login.username().to_string());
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

    /// Nom du compte, tel que le serveur l'écrit, et session.
    fn open_session(&self, username: &str, password: &str) -> Attempt<(String, String)> {
        #[derive(Deserialize)]
        struct Account {
            username: String,
        }
        let body = serde_json::json!({ "username": username, "password": password });
        let response = self
            .http
            .post(format!("{}/api/session", self.server))
            .header("Content-Type", "application/json")
            .body(body.to_string())
            .send()
            .map_err(unreachable)?;
        let response = check(response, LoginProblem::InvalidCredentials)?;
        let session = session_cookie(&response).ok_or(Some(LoginProblem::Unreachable))?;
        let account: Account = parse(response)?;
        Ok((account.username, session))
    }

    fn play_token(&self, session: &str) -> Attempt<Credentials> {
        #[derive(Deserialize)]
        struct PlayToken {
            username: String,
            token: String,
        }
        let response = self
            .http
            .post(format!("{}/api/session/play-token", self.server))
            .header(COOKIE, format!("{SESSION_COOKIE}={session}"))
            .send()
            .map_err(unreachable)?;
        let token: PlayToken = parse(check(response, LoginProblem::Expired)?)?;
        if !browser::is_valid(&token.username, &token.token) {
            return Err(Some(LoginProblem::Unreachable));
        }
        Ok(Credentials {
            username: token.username,
            token: token.token,
        })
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
        assert_eq!(session, ("Player".into(), "abc123".into()));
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
    fn gets_a_play_token_with_the_session() {
        let (site, request) = site(
            "HTTP/1.1 200 OK\nConnection: close\n\n{\"username\":\"player\",\"token\":\"~abcdefgh12\"}",
        );
        let credentials = site.play_token("abc123").ok().unwrap();
        assert_eq!(credentials.token, "~abcdefgh12");
        let request = request.join().unwrap().to_lowercase();
        assert!(request.starts_with("post /api/session/play-token "));
        assert!(request.contains("cookie: emu129_session=abc123"));
    }

    #[test]
    fn asks_to_log_in_again_when_the_session_is_gone() {
        let (site, _) = site("HTTP/1.1 401 Unauthorized\nConnection: close\n\n{}");
        let problem = site.play_token("old").err();
        assert_eq!(problem, Some(Some(LoginProblem::Expired)));
    }
}
