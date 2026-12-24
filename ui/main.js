// Affiche l'avancement de la mise à jour de l'Uplauncher, menée par src-tauri/src/self_update.rs.
(async function () {
  const { core, event } = window.__TAURI__;
  const statusText = document.getElementById("status");
  const progress = document.getElementById("progress");

  function show(status) {
    const texts = {
      checking: "Recherche de mises à jour…",
      downloading: `Téléchargement de la version ${status.version}…`,
      installing: `Installation de la version ${status.version}…`,
      upToDate: "L'Uplauncher est à jour.",
      failed: "Mise à jour impossible pour le moment. Elle sera retentée au prochain lancement.",
    };
    statusText.textContent = texts[status.step];
    progress.hidden = status.step === "upToDate" || status.step === "failed";
    if (typeof status.percent === "number") progress.value = status.percent;
    else progress.removeAttribute("value");
  }

  let received = false;
  await event.listen("update-status", ({ payload }) => {
    received = true;
    show(payload);
  });
  const snapshot = await core.invoke("update_status");
  document.getElementById("version").textContent = snapshot.version;
  if (!received) show(snapshot.status);
})();
