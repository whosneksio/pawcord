/// <reference path="../pawcord.d.ts" />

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

export function onStart() {
  reminders().forEach(arm);
}

// Nobody else sees a command or its reply, unless `run` returns allow() or modify(...).
pawcord.commands.register({
  name: "note",
  description: "Keeps a text",
  run({ args, reply }) {
    if (!args) return reply("Write something behind it.");
    pawcord.storage.set("notes", [...notes(), args]);
    reply(`Noted as number ${notes().length}.`);
  },
});

pawcord.commands.register({
  name: "notes",
  description: "Shows what was kept",
  run({ reply }) {
    reply(notes().map((note, i) => `${i + 1}. ${note}`).join("\n") || "There are no notes.");
  },
});

pawcord.commands.register({
  name: "unnote",
  description: "Forgets the note with this number",
  run({ args, reply }) {
    const kept = notes().filter((_, i) => i + 1 !== Number(args));
    if (kept.length === notes().length) return reply("There is no note with this number.");
    pawcord.storage.set("notes", kept);
    reply("The note is gone.");
  },
});

pawcord.commands.register({
  name: "remind",
  description: "Shows a text later, such as /remind 10m tea",
  run({ args, reply }) {
    const [, count, unit, what] = /^(\d+)([smhd])\s+(\S[^]*)$/.exec(args) ?? [];
    if (!what) return reply("Like this: /remind 10m tea. s, m, h and d are fine.");
    const wait = Number(count) * UNITS[unit];
    if (wait > LONGEST) return reply("20 days is the most.");
    if (reminders().length >= 40) return reply("There are 40 reminders already.");
    const last = pawcord.storage.get("last") ?? 0;
    const reminder = { id: last + 1, at: Date.now() + wait, text: what };
    pawcord.storage.set("last", reminder.id);
    pawcord.storage.set("reminders", [...reminders(), reminder]);
    arm(reminder);
    reply(`A reminder comes in ${count}${unit}, or at the next start if pawcord is closed then.`);
  },
});

pawcord.commands.register({
  name: "link",
  description: "Shows the parts of a link",
  run({ args, reply }) {
    const url = URL.parse(args);
    if (!url) return reply("This is no link.");
    const parts = [...url.searchParams].map(([name, value]) => `${name} = ${value}`);
    reply([`${url.host}${url.pathname}`, ...parts].join("\n"));
  },
});

pawcord.commands.register({
  name: "lenny",
  description: "Sends ( ͡° ͜ʖ ͡°) behind your text. Everyone sees it",
  run: ({ args, req }) => modify({ json: { ...req.json, content: `${args} ( ͡° ͜ʖ ͡°)`.trim() } }),
});

// The commands of all plugins.
pawcord.commands.enableHelp("pawcord");
