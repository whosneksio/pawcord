/// <reference path="../pawcord.d.ts" />

// A translation takes longer than Phoenix should wait. So each message shows at once as it is, and an update
// that only this Phoenix gets adds the translation.

const BATCH = 25;
const PAUSE = 300;
/** How long to leave the service alone after an error. */
const REST = 60_000;
const KEPT = 500;

/** Translations by message id, and the text they are of. An empty one: there is nothing to show. */
const done = new Map();
/** Messages without one, by id. */
const waiting = new Map();
let timer;
let restUntil = 0;

pawcord.settings.onChange("target", () => done.clear());

const withNote = (message, note) => ({
  ...message,
  content: message.content + note.split("\n").map((line) => `\n-# 🌐 ${line}`).join(""),
});

const known = (message) => {
  const found = done.get(message.id);
  return found?.of === message.content ? found.note : undefined;
};

function isWanted(message) {
  // Your own: the note would be in the box when you edit one.
  return /\p{L}/u.test(message.content ?? "") && message.author?.id !== pawcord.state.currentUserId();
}

function ask(message) {
  if (Date.now() < restUntil) return;
  waiting.set(message.id, message);
  timer ??= setTimeout(translate, PAUSE);
}

async function translate() {
  timer = undefined;
  const batch = [...waiting.values()].slice(0, BATCH);
  batch.forEach(({ id }) => waiting.delete(id));
  if (waiting.size) timer = setTimeout(translate, PAUSE);
  const target = pawcord.settings.get("target");
  const api_key = pawcord.settings.get("api_key");
  try {
    const answer = await pawcord.http.fetch(`https://${pawcord.settings.get("host")}/translate`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        q: batch.map(({ content }) => content),
        source: "auto",
        target,
        format: "text",
        ...(api_key && { api_key }),
      }),
    });
    if (answer.status !== 200) throw new Error(`the service answered with status ${answer.status}`);
    const { translatedText: texts, detectedLanguage: languages } = answer.json();
    const updates = [];
    batch.forEach((message, i) => {
      const same = languages?.[i]?.language === target || texts[i].trim() === message.content.trim();
      done.set(message.id, { of: message.content, note: same ? "" : texts[i].trim() });
      if (!same) updates.push({ event: "MESSAGE_UPDATE", data: withNote(message, texts[i].trim()) });
    });
    for (const id of done.keys()) {
      if (done.size <= KEPT) break;
      done.delete(id);
    }
    if (updates.length) pawcord.gateway.injectAll(updates);
  } catch (error) {
    restUntil = Date.now() + REST;
    waiting.clear();
    pawcord.log.warn("no translations for a minute:", error);
  }
}

/** @type {Pawcord.OnDispatch} */
export function onDispatch({ data: message }) {
  if (pawcord.settings.get("channels").includes(message.channel_id) && isWanted(message)) ask(message);
  return allow();
}

/** @type {Pawcord.OnResponse} */
export function onResponse(req, body) {
  const channel = req.path.split("/")[2];
  if (!Array.isArray(body) || !pawcord.settings.get("channels").includes(channel)) return allow();
  // Phoenix ignores an update that does not say which server it is about, and a history does not.
  const guild_id = pawcord.state.channel(channel)?.guildId;
  let changed = false;
  const page = body.map((message) => {
    if (!isWanted(message)) return message;
    const note = known(message);
    if (note === undefined) ask(guild_id ? { ...message, guild_id } : message);
    if (!note) return message;
    changed = true;
    return withNote(message, note);
  });
  return changed ? modify({ body: page }) : allow();
}
