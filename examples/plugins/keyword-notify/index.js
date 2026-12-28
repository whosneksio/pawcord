/// <reference path="../pawcord.d.ts" />

const EPHEMERAL = 1 << 6;
const DISCORD_EPOCH = 1420070400000;

export const settings = defineSettings({
  keywords: {
    type: "string",
    label: "Keywords",
    description: "With commas between them. Upper and lower case are the same.",
    default: "",
  },
  whole_words: { type: "bool", label: "Only whole words", default: true },
  alert: {
    type: "select",
    label: "Alert",
    description: "toast: a short message over Discord's window. message: a note below the message that only you see. log: only a line in pawcord's log.",
    default: "toast",
    options: ["toast", "message", "log"],
  },
  ignore_bots: { type: "bool", label: "Ignore bots", default: true },
});

let keywords = [];
const readKeywords = (text) => {
  keywords = text.split(",").map((word) => word.trim().toLowerCase()).filter(Boolean);
};
readKeywords(pawcord.settings.get("keywords"));
pawcord.settings.onChange("keywords", readKeywords);

const isLetter = (char) => char !== undefined && /[\p{L}\p{N}_]/u.test(char);

function has(text, word) {
  const whole = pawcord.settings.get("whole_words");
  for (let at = text.indexOf(word); at >= 0; at = text.indexOf(word, at + 1)) {
    if (!whole || (!isLetter(text[at - 1]) && !isLetter(text[at + word.length]))) return true;
  }
  return false;
}

/** A message from "pawcord" that only this Phoenix knows. */
function note(channel, content) {
  const now = Date.now();
  pawcord.gateway.inject("MESSAGE_CREATE", {
    id: String(BigInt(now - DISCORD_EPOCH) << 22n),
    channel_id: channel,
    type: 0,
    flags: EPHEMERAL,
    content,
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

export function onStart() {
  pawcord.log.info(`${pawcord.storage.get("found") ?? 0} keywords found so far`);
}

/** @type {Pawcord.OnDispatch} */
export function onDispatch({ data: message }) {
  const { author, content, channel_id: channel } = message;
  if (!content || !author || author.id === pawcord.state.currentUserId()) return allow();
  if (author.bot && pawcord.settings.get("ignore_bots")) return allow();
  const text = content.toLowerCase();
  const word = keywords.find((word) => has(text, word));
  if (word === undefined) return allow();

  pawcord.storage.set("found", (pawcord.storage.get("found") ?? 0) + 1);
  pawcord.log.info(`"${word}" in channel ${channel}, message ${message.id}`);
  const name = author.global_name ?? author.username;
  const alert = pawcord.settings.get("alert");
  if (alert === "toast") pawcord.ui.toast({ title: `${name} wrote "${word}"`, body: content });
  if (alert === "message") note(channel, `🔔 ${name} wrote **${word}**`);
  return allow();
}
