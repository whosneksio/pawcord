/// <reference path="../pawcord.d.ts" />

const LONGEST = 4000;

let snippets = new Map();

function read(lines) {
  snippets = new Map();
  for (const line of lines) {
    const [, name, text] = /^\s*([\p{L}\p{N}_-]+)\s*=>\s*([^]+)$/u.exec(line) ?? [];
    if (name === undefined) pawcord.log.warn("this is no snippet, it needs name => text:", line);
    else snippets.set(name, text.replaceAll("\\n", "\n"));
  }
}
read(pawcord.settings.get("snippets"));
pawcord.settings.onChange("snippets", read);

/** @type {Pawcord.OnRequest} */
export function onRequest(req) {
  const content = req.json?.content;
  const prefix = pawcord.settings.get("prefix");
  if (typeof content !== "string" || !prefix || !snippets.size) return allow();
  // `split` keeps the spaces, which are each second part.
  const written = content.split(/(\s+)/).map((word) =>
    (word.startsWith(prefix) && snippets.get(word.slice(prefix.length))) || word).join("");
  if (written === content) return allow();
  if (written.length > LONGEST) {
    pawcord.ui.toast({ title: "Too long with its snippets, sent as you wrote it", level: "warn" });
    return allow();
  }
  return modify({ json: { ...req.json, content: written } });
}
