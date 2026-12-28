/// <reference path="../pawcord.d.ts" />

// Discord's client first asks for a place for each file, and names the file there. It names it again in the
// message, together with the place.

const LETTERS = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
const SPOILER = "SPOILER_";

function newName(old) {
  // Two endings such as .tar.gz belong together.
  const ending = /(\.tar)?\.[A-Za-z0-9]{1,10}$/.exec(old)?.[0] ?? "";
  const spoiler = old.startsWith(SPOILER) ? SPOILER : "";
  const method = pawcord.settings.get("method");
  let name = "";
  if (method === "constant") name = pawcord.settings.get("constant");
  if (method === "time") name = String(Date.now());
  if (!name) {
    const length = Math.round(pawcord.settings.get("length"));
    name = Array.from({ length }, () => LETTERS[Math.floor(Math.random() * LETTERS.length)]).join("");
  }
  return spoiler + name + ending;
}

/** @type {Pawcord.OnRequest} */
export function onRequest(req) {
  const list = req.path.endsWith("/attachments") ? "files" : "attachments";
  const files = req.json?.[list];
  if (!Array.isArray(files) || !files.some((file) => file.filename)) return allow();
  const renamed = files.map((file) =>
    file.filename ? { ...file, filename: newName(file.filename) } : file);
  return modify({ json: { ...req.json, [list]: renamed } });
}
