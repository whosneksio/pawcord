/// <reference path="../pawcord.d.ts" />

// Op 4 is Phoenix telling Discord about your voice state. It is sent when you join, mute or deafen, so a
// changed setting counts from the next of these on.

/** @type {Pawcord.OnClientOp} */
export function onClientOp({ data }) {
  // Without a channel, it is about leaving.
  if (!data?.channel_id) return allow();
  return modify({
    data: {
      ...data,
      self_deaf: data.self_deaf || pawcord.settings.get("deafened"),
      self_mute: data.self_mute || pawcord.settings.get("muted"),
    },
  });
}
