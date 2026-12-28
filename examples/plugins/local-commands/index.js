/// <reference path="../pawcord.d.ts" />

const EPHEMERAL = 1 << 6;
const DISCORD_EPOCH = 1420070400000;
const UNITS = { s: 1000, m: 60_000, h: 3_600_000, d: 86_400_000 };
/** A timer can't wait longer. */
const LONGEST = 20 * UNITS.d;

const notes = () => pawcord.storage.get("notes") ?? [];
const reminders = () => pawcord.storage.get("reminders") ?? [];

function arm(reminder) {
  setTimeout(() => {
    pawcord.ui.toast({ title: "Reminder", body: reminder.text, durationMs: 15000 });
    pawcord.storage.set("reminders", reminders().filter(({ id }) => id !== reminder.id));
  }, reminder.at - Date.now());
}

// Text to show only here, or { send } for text that everyone gets.
const COMMANDS = {
  help: () => Object.keys(COMMANDS).map((name) => pawcord.settings.get("prefix") + name).join(", "),
  shrug: (text) => ({ send: `${text} ¯\\\\_(ツ)\\_/¯`.trim() }),
  note(text) {
    if (!text) return "Write something behind it.";
    pawcord.storage.set("notes", [...notes(), text]);
    return `Noted as number ${notes().length}.`;
  },
  notes: () => notes().map((note, i) => `${i + 1}. ${note}`).join("\n") || "There are no notes.",
  unnote(text) {
    const kept = notes().filter((_, i) => i + 1 !== Number(text));
    if (kept.length === notes().length) return "There is no note with this number.";
    pawcord.storage.set("notes", kept);
    return "The note is gone.";
  },
  remind(text) {
    const [, count, unit, what] = /^(\d+)([smhd])\s+(\S[^]*)$/.exec(text) ?? [];
    if (!what) return "Like this: remind 10m tea. s, m, h and d are fine.";
    const wait = count * UNITS[unit];
    if (wait > LONGEST) return "20 days is the most.";
    if (reminders().length >= 40) return "There are 40 reminders already.";
    const last = pawcord.storage.get("last") ?? 0;
    const reminder = { id: last + 1, at: Date.now() + wait, text: what };
    pawcord.storage.set("last", reminder.id);
    pawcord.storage.set("reminders", [...reminders(), reminder]);
    arm(reminder);
    return `A reminder comes in ${count}${unit}, or at the next start if pawcord is closed then.`;
  },
};

export function onStart() {
  reminders().forEach(arm);
}

/** Phoenix takes this for its own message having arrived, so it leaves the box and is not marked as failed. */
function answer(req, content) {
  const now = Date.now();
  return respond(200, {
    id: String(BigInt(now - DISCORD_EPOCH) << 22n),
    channel_id: req.path.split("/")[2],
    nonce: req.json.nonce,
    type: 0,
    flags: EPHEMERAL,
    content: content.slice(0, 2000),
    author: { id: "1", username: "pawcord", global_name: "pawcord", discriminator: "0000", avatar: null, bot: true },
    timestamp: new Date(now).toISOString(),
    edited_timestamp: null,
    tts: false,
    pinned: false,
    mention_everyone: false,
    mentions: [],
    mention_roles: [],
    attachments: [],
    embeds: [],
  });
}

/** @type {Pawcord.OnRequest} */
export function onRequest(req) {
  const content = req.json?.content;
  const prefix = pawcord.settings.get("prefix");
  if (typeof content !== "string" || !prefix || !content.startsWith(prefix)) return allow();
  const [, name, text] = /^(\S*)\s*([^]*)$/.exec(content.slice(prefix.length));
  // All others are text, such as "..." or a command of a bot.
  if (!Object.hasOwn(COMMANDS, name)) return allow();
  const result = COMMANDS[name](text.trim());
  if (typeof result === "string") return answer(req, result);
  return modify({ json: { ...req.json, content: result.send } });
}
