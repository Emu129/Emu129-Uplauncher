//! « Rester connecté » : la clé donnée par le serveur est gardée dans le coffre du système (Gestionnaire
//! d'identification de Windows, Trousseau de Mac, Secret Service de Linux), jamais dans un fichier de l'Uplauncher.

use keyring::{Entry, Error, Result};
use serde::{Deserialize, Serialize};

// Les tests n'effacent pas la connexion de celui qui les lance.
const SERVICE: &str = if cfg!(test) {
    "org.emu129.uplauncher.test"
} else {
    "org.emu129.uplauncher"
};
const ENTRY: &str = "login";

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct Saved {
    pub username: String,
    pub key: String,
}

pub fn save(saved: &Saved) -> Result<()> {
    let text = serde_json::to_string(saved).expect("two strings");
    Entry::new(SERVICE, ENTRY)?.set_password(&text)
}

/// Rien de gardé, ou pas de coffre sur ce système (certains Linux) : le joueur se connecte à la main.
pub fn load() -> Option<Saved> {
    match Entry::new(SERVICE, ENTRY).and_then(|entry| entry.get_password()) {
        Ok(text) => serde_json::from_str(&text).ok(),
        Err(Error::NoEntry) => None,
        Err(error) => {
            log::warn!("Cannot read the system vault: {error}");
            None
        }
    }
}

pub fn clear() {
    match Entry::new(SERVICE, ENTRY).and_then(|entry| entry.delete_credential()) {
        Ok(()) | Err(Error::NoEntry) => {}
        Err(error) => log::warn!("Cannot clear the system vault: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Les machines Linux de la CI n'ont pas de coffre : à lancer à la main, avec --ignored.
    #[test]
    #[cfg_attr(target_os = "linux", ignore = "needs a Secret Service")]
    fn keeps_the_login_in_the_system_vault() {
        let saved = |key: &str| Saved {
            username: "Player".into(),
            key: key.into(),
        };
        save(&saved("first")).unwrap();
        save(&saved("second")).unwrap();
        assert_eq!(load(), Some(saved("second")));
        clear();
        assert_eq!(load(), None);
        clear();
    }
}
