/// <reference path="../pawcord.d.ts" />

const EVERYWHERE = /^(utm_\w+|fbclid|gclid|dclid|msclkid|yclid|twclid|igshid|igsh|mc_[ce]id|_hs(enc|mi)|mkt_tok|vero_id|wickedid|oly_(anon|enc)_id)$/i;

/** These names mean something else on other sites. */
const ON_SITE = [
  [/(^|\.)(youtube\.com|youtu\.be|spotify\.com)$/, /^(si|feature|pp)$/],
  [/(^|\.)(twitter|x)\.com$/, /^(s|t|ref_src|ref_url)$/],
  [/(^|\.)tiktok\.com$/, /^(_r|_t|is_from_webapp|sender_device|web_id)$/],
  [/(^|\.)amazon\.[a-z.]+$/, /^(ref_?|pf_rd_\w+|pd_rd_\w+|qid|sr|sprefix|crid|dib|dib_tag)$/],
  [/(^|\.)reddit\.com$/, /^(share_id|rdt|ref|ref_source)$/],
];

let extra = [];
const readExtra = (text) => {
  extra = text.split(",").map((name) => name.trim()).filter(Boolean);
};
readExtra(pawcord.settings.get("extra"));
pawcord.settings.onChange("extra", readExtra);

function cleanLink(link) {
  const [, start, host, path, query, end] =
    /^(https?:\/\/([^/?#]+))([^?#]*)\?([^#]*)(.*)$/i.exec(link) ?? [];
  if (!query) return link;
  const site = ON_SITE.find(([hosts]) => hosts.test(host.toLowerCase()))?.[1];
  const kept = query.split("&").filter((pair) => {
    const name = pair.split("=")[0];
    return !EVERYWHERE.test(name) && !site?.test(name) && !extra.includes(name);
  });
  return start + path + (kept.length ? "?" + kept.join("&") : "") + end;
}

// Without brackets and the like, which end a link in Discord's Markdown.
const clean = (text) => text.replace(/https?:\/\/[^\s<>()|*`"]+/gi, cleanLink);

/** @type {Pawcord.OnRequest} */
export function onRequest(req) {
  const content = req.json?.content;
  if (typeof content !== "string") return allow();
  const cleaned = clean(content);
  return cleaned === content ? allow() : modify({ json: { ...req.json, content: cleaned } });
}

/** @type {Pawcord.OnResponse} */
export function onResponse(_req, body) {
  if (!pawcord.settings.get("clean_history") || !Array.isArray(body)) return allow();
  let changed = false;
  for (const message of body) {
    const cleaned = clean(message.content ?? "");
    if (cleaned !== (message.content ?? "")) {
      message.content = cleaned;
      changed = true;
    }
  }
  return changed ? modify({ body }) : allow();
}
