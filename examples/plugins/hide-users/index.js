/// <reference path="../pawcord.d.ts" />

const isHidden = (id) => id !== undefined && pawcord.settings.get("users").includes(id);

/** @type {Pawcord.OnDispatch} */
export function onDispatch({ name, data }) {
  if (isHidden(name === "TYPING_START" ? data.user_id : data.author?.id)) return drop();
  // A reply brings the message it answers.
  if (!isHidden(data.referenced_message?.author?.id)) return allow();
  return modify({ data: { ...data, referenced_message: empty(data.referenced_message) } });
}

const empty = (message) =>
  ({ ...message, content: "-# hidden", attachments: [], embeds: [], sticker_items: [], components: [] });

/** @type {Pawcord.OnResponse} */
export function onResponse(_req, body) {
  if (!Array.isArray(body)) return allow();
  let changed = false;
  // They stay as empty ones: a page with fewer messages would look like the end of the channel.
  const page = body.map((message) => {
    let shown = message;
    if (isHidden(message.author?.id)) shown = empty(shown);
    if (isHidden(message.referenced_message?.author?.id)) {
      shown = { ...shown, referenced_message: empty(message.referenced_message) };
    }
    changed ||= shown !== message;
    return shown;
  });
  return changed ? modify({ body: page }) : allow();
}
