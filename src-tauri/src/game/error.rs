//! Ce qui peut empêcher l'installation. La page affiche un message selon `code()`, le détail va dans le journal.

use std::fmt;
use std::io;

#[derive(Debug)]
pub enum Error {
    /// Serveur injoignable ou connexion coupée.
    Network(String),
    /// Le site publie une nouvelle version pendant le téléchargement, ou un fichier abîmé.
    Content(String),
    Signature(String),
    UplauncherTooOld(u32),
    DiskFull {
        needed: u64,
        available: u64,
    },
    /// Un autre Uplauncher travaille déjà dans ce dossier.
    Busy,
    /// Dossier choisi déjà occupé par autre chose que le jeu.
    NotEmpty,
    Write(io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Network(_) => "network",
            Self::Content(_) => "content",
            Self::Signature(_) => "signature",
            Self::UplauncherTooOld(_) => "uplauncherTooOld",
            Self::DiskFull { .. } => "diskFull",
            Self::Busy => "busy",
            Self::NotEmpty => "notEmpty",
            Self::Write(_) => "write",
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Network(reason) => write!(f, "network: {reason}"),
            Self::Content(reason) => write!(f, "unexpected content: {reason}"),
            Self::Signature(reason) => write!(f, "signature refused: {reason}"),
            Self::UplauncherTooOld(format) => write!(f, "unknown manifest format {format}"),
            Self::DiskFull { needed, available } => {
                write!(f, "disk full: {needed} bytes needed, {available} available")
            }
            Self::Busy => write!(f, "folder used by another uplauncher"),
            Self::NotEmpty => write!(f, "folder already used by something else"),
            Self::Write(error) => write!(f, "cannot write: {error}"),
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Self::DiskFull {
                needed: 0,
                available: 0,
            },
            _ => Self::Write(error),
        }
    }
}

impl From<reqwest::Error> for Error {
    fn from(error: reqwest::Error) -> Self {
        Self::Network(format!("{error:?}"))
    }
}
