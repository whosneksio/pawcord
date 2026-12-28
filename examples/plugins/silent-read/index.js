/// <reference path="../pawcord.d.ts" />

/** @type {Pawcord.OnRequest} */
export function onRequest(req) {
  const channel = req.path.split("/")[2];
  if (pawcord.settings.get("report_in").includes(channel)) return allow();
  // "Mark As Read" for a whole server is another request, which goes out as always.
  return respond(200, { token: null });
}
