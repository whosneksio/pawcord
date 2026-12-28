/// <reference path="../pawcord.d.ts" />

let rules = [];

function readRules(text) {
  rules = [];
  for (const line of text.split("\n")) {
    if (!line.trim() || line.trim().startsWith("#")) continue;
    const at = line.indexOf("=>");
    const from = line.slice(0, at).trim();
    const to = line.slice(at + 2).trim();
    if (at < 0 || !from) {
      pawcord.log.warn("this rule has no text before =>:", line);
      continue;
    }
    const regex = /^\/(.+)\/([gimsuv]*)$/.exec(from);
    try {
      rules.push(regex
        ? { from: new RegExp(regex[1], [...new Set(regex[2] + "g")].join("")), to }
        // As a function, so that a $ in the new text is only a $.
        : { from, to: () => to });
    } catch (error) {
      pawcord.log.warn("this rule is no regex:", line, error);
    }
  }
}
readRules(pawcord.settings.get("rules"));
pawcord.settings.onChange("rules", readRules);

const replace = (text) => rules.reduce((text, { from, to }) => text.replaceAll(from, to), text);

/** @type {Pawcord.OnRequest} */
export function onRequest(req) {
  const content = req.json?.content;
  if (typeof content !== "string" || !rules.length) return allow();
  if (content.length > pawcord.settings.get("longest")) return allow();
  const replaced = pawcord.settings.get("skip_code")
    // `split` keeps what the group matched, so each second part is code.
    ? content.split(/(```[^]*?```|`[^`\n]+`)/).map((part, i) => (i % 2 ? part : replace(part))).join("")
    : replace(content);
  return replaced === content ? allow() : modify({ json: { ...req.json, content: replaced } });
}
