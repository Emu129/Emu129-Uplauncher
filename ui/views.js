// Ce que la page montre pour chaque état : titre, détails, dossier, boutons, et avancement (nombre de 0 à 100, null
// s'il est inconnu, absent s'il n'y a rien en cours). Testé par tools/views.test.mjs.

const FAILURES = {
  network: ["Connexion au serveur impossible.",
    "Vérifie ta connexion à Internet, puis réessaie. Ce qui est déjà téléchargé est gardé."],
  content: ["Le téléchargement n'est pas conforme.",
    "Le serveur est peut-être en cours de mise à jour. Réessaie dans quelques minutes."],
  signature: ["Le jeu proposé par le serveur n'est pas signé par Alaxar.",
    "Par sécurité, rien n'a été installé. Réessaie plus tard."],
  uplauncherTooOld: ["Cette version de l'Uplauncher est trop ancienne.",
    "Ferme l'Uplauncher et relance-le pour qu'il se mette à jour."],
  diskFull: ["Il n'y a plus assez de place sur le disque.",
    "Libère de la place puis réessaie, ou choisis un autre dossier."],
  busy: ["Un autre Uplauncher travaille déjà dans ce dossier.", "Ferme-le, puis réessaie."],
  notEmpty: ["Ce dossier contient déjà d'autres fichiers.", "Choisis un dossier vide."],
  write: ["Impossible d'écrire dans ce dossier.",
    "Choisis un dossier qui t'appartient, par exemple dans tes documents."],
};
/** Pourquoi un jeu déjà installé reste dans sa version. */
const PROBLEMS = {
  network: "Le serveur ne répond pas. Tu gardes cette version en attendant.",
  content: "Le téléchargement n'est pas conforme, réessaie dans quelques minutes.",
  signature: "La nouvelle version n'est pas signée par Alaxar : par sécurité, elle a été refusée.",
  uplauncherTooOld: "Ferme l'Uplauncher et relance-le : il doit d'abord se mettre à jour lui-même.",
  diskFull: "Il n'y a pas assez de place sur le disque pour la mise à jour.",
  busy: "Le jeu ou un autre Uplauncher est ouvert. Ferme-le, puis réessaie.",
  notEmpty: "Le dossier contient d'autres fichiers.",
  write: "Impossible d'écrire dans le dossier du jeu.",
};
/** Erreurs qu'un autre dossier peut régler. */
const FOLDER_FAILURES = ["diskFull", "busy", "notEmpty", "write"];

const number = (value, digits) =>
  value.toLocaleString("fr-FR", { minimumFractionDigits: digits, maximumFractionDigits: digits });

export function size(bytes) {
  return bytes < 1e9 ? `${number(Math.floor(bytes / 1e6), 0)} Mo` : `${number(bytes / 1e9, 1)} Go`;
}

export function updateView(status) {
  switch (status.step) {
    case "downloading":
      return { title: `Téléchargement de la version ${status.version} de l'Uplauncher…`, progress: status.percent };
    case "installing":
      return { title: `Installation de la version ${status.version} de l'Uplauncher…`, progress: null };
    default:
      return { title: "Recherche de mises à jour…", progress: null };
  }
}

export function gameView(status) {
  switch (status.step) {
    case "notInstalled": {
      const { download, needed, available } = status.space;
      const enough = available >= needed;
      return {
        title: enough ? "Le jeu n'est pas encore installé." : "Il n'y a pas assez de place dans ce dossier.",
        details: enough
          ? `${size(download)} à télécharger, ${size(needed)} sur le disque (${size(available)} disponibles).`
          : `Il faut ${size(needed)}, il reste ${size(available)}. Libère de la place ou choisis un autre dossier.`,
        directory: status.directory,
        buttons: [enough ? "install" : "retry", "choose"],
      };
    }
    case "installing": {
      const { done, total } = status.progress;
      const percent = total > 0 ? Math.floor((done / total) * 100) : 100;
      return {
        title: `${status.update ? "Mise à jour" : "Installation"} du jeu… ${percent} %`,
        details: `${size(done)} sur ${size(total)}. Tu peux fermer la fenêtre, le téléchargement reprendra où il en était.`,
        progress: percent,
      };
    }
    case "installed": {
      const problem = status.problem && PROBLEMS[status.problem];
      return {
        title: problem ? "Le jeu est installé, mais pas mis à jour." : "Le jeu est installé et à jour.",
        details: `Version ${status.version}. ${problem ?? "Il se lancera d'ici dans une prochaine version de l'Uplauncher."}`,
        directory: status.directory,
        buttons: problem ? ["retry", "repair"] : ["repair"],
      };
    }
    case "failed": {
      const [title, details] = FAILURES[status.reason];
      return {
        title,
        details,
        directory: status.directory,
        buttons: FOLDER_FAILURES.includes(status.reason) ? ["retry", "choose"] : ["retry"],
      };
    }
    default:
      return { title: "Vérification du jeu…", progress: null };
  }
}
