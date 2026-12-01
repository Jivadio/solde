// Remote-browser page. No logging, no storage: input goes to the server and is dropped.
const $ = (id) => document.getElementById(id);
const post = (path, body) => fetch(path, {
  method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body ?? {}),
});
let status = null;
let viewport = { width: 1000, height: 760 };
let lastUrl = null;

$("preset").addEventListener("change", () => { $("customRow").hidden = $("preset").value !== "custom"; });
$("start").addEventListener("click", async () => {
  $("err").textContent = "";
  const body = { region: $("region").value, preset: $("preset").value };
  if (body.preset === "custom") body.probes = $("custom").value;
  const r = await post("/api/start", body);
  if (!r.ok) $("err").textContent = "Démarrage refusé : " + (await r.text());
});
$("stop").addEventListener("click", async () => {
  await post("/api/stop");
  $("phase").textContent = "arrêté";
  setTimeout(() => location.reload(), 1500);
});

const screen = $("screen");
const kbd = $("kbd");
screen.addEventListener("click", (e) => {
  const r = screen.getBoundingClientRect();
  const x = ((e.clientX - r.left) / r.width) * viewport.width;
  const y = ((e.clientY - r.top) / r.height) * viewport.height;
  post("/api/input", { type: "click", x, y });
  kbd.focus({ preventScroll: true });
});
screen.addEventListener("wheel", (e) => {
  e.preventDefault();
  post("/api/input", { type: "scroll", dy: e.deltaY });
}, { passive: false });
kbd.addEventListener("input", () => {
  if (kbd.value) post("/api/input", { type: "text", text: kbd.value });
  kbd.value = "";
});
kbd.addEventListener("beforeinput", (e) => {
  if (e.inputType && e.inputType.startsWith("delete")) {
    e.preventDefault();
    post("/api/input", { type: "key", key: "Backspace" });
  }
});
kbd.addEventListener("keydown", (e) => {
  if (e.ctrlKey || e.metaKey || e.altKey) return;
  if (e.key.length > 1 && e.key !== "Unidentified" && e.key !== "Backspace" && e.key !== "Process") {
    e.preventDefault();
    post("/api/input", { type: "key", key: e.key });
  }
});

async function pollFrame() {
  if (status && status.phase === "login") {
    try {
      const r = await fetch("/api/frame", { cache: "no-store" });
      if (r.status === 200) {
        const url = URL.createObjectURL(await r.blob());
        screen.src = url;
        if (lastUrl) URL.revokeObjectURL(lastUrl);
        lastUrl = url;
      }
    } catch { /* retry */ }
  }
  setTimeout(pollFrame, 250);
}

const PHASES = {
  idle: "prêt", login: "navigateur distant ouvert", probing: "login fait, sondes en cours",
  done: "test terminé", error: "erreur",
};
async function pollStatus() {
  try {
    status = await (await fetch("/api/status", { cache: "no-store" })).json();
    viewport = status.viewport;
    const p = status.phase;
    $("phase").textContent = PHASES[p] ?? p;
    $("setup").hidden = p === "login" || p === "probing" || p === "done";
    $("remote").hidden = p !== "login";
    $("result").hidden = !(p === "probing" || p === "done" || p === "error");
    if (p === "login") $("idle").textContent = `Arrêt auto dans ${Math.ceil(status.idleLeftS / 60)} min sans action.`;
    if (p === "error") $("err").textContent = "Erreur : " + status.errorCode;
    if (p === "error") $("setup").hidden = false;
    if (p === "probing") {
      $("resultText").textContent = `Sondes ${status.probes} min en cours (${Math.floor(status.probeElapsedS / 60)} min écoulées). Tu peux fermer cet onglet : le rapport est aussi écrit côté serveur.`;
    } else if (p === "done") {
      $("resultText").textContent = "Test terminé. Rapport (scrubbé) :";
    } else if (p === "error") {
      $("resultText").textContent = "Le test s'est arrêté sur une erreur. Rapport partiel :";
    }
    $("report").textContent = status.report ? JSON.stringify(status.report, null, 2) : "(pas encore de rapport)";
  } catch {
    $("phase").textContent = "serveur arrêté";
  }
  setTimeout(pollStatus, 1500);
}
pollStatus();
pollFrame();
