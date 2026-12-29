// The API of pawcord's user plugins. pawcord writes this file into its `plugins` folder at each start.
//
// In a plugin, for autocompletion:
//
//   /// <reference path="../pawcord.d.ts" />
//
//   /** @type {Pawcord.OnRequest} */
//   export const onRequest = (req) => allow();
//
// "Unsafe" below means a plugin with `unsafe = true` in its manifest. It runs only if config.toml has
// `allow_unsafe = true` below `[user-plugins.<id>]` and `allow_unsafe_plugins = true` below `[general]`.
// It can see and change the user's login.

declare namespace Pawcord {
  type Json = null | boolean | number | string | Json[] | { [key: string]: Json };

  /** A request of Phoenix to Discord's API. Changing the object does nothing: return `modify(...)`. */
  interface ApiRequest {
    readonly method: "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | string;
    readonly host: string;
    /** Without `/api/v9`, such as `/channels/1/messages`. Tokens in it are `[redacted]`, unless unsafe. */
    readonly path: string;
    /** Without the `?`, still encoded. `null` if there is none, or, unless unsafe, if it has a secret. */
    readonly query: string | null;
    /** With names in small letters. Only harmless ones, or all of them if unsafe. */
    readonly headers: Readonly<Record<string, string>>;
    /**
     * `null` unless the route in the manifest has `body = true` and the body is JSON of 1 MB at most.
     * Always `null` in `onResponse`. Secrets in it are `[redacted:0]` and so on: leave them where they are.
     * If unsafe, they are as they were sent.
     */
    readonly json: any;
  }

  /** An event from Discord on its way to Phoenix. */
  interface DispatchEvent {
    /** Such as `MESSAGE_CREATE`. `READY`, `READY_SUPPLEMENTAL` and `RESUMED` only if unsafe. */
    readonly name: string;
    readonly data: any;
  }

  /** A message of Phoenix to the gateway. */
  interface ClientOp {
    /** 1, 2 and 6 only if unsafe. */
    readonly op: number;
    readonly data: any;
  }

  interface RequestChanges {
    /** The whole new body. */
    json?: Json | object;
    /** The whole new query, encoded. An empty one removes it. */
    query?: string;
    /**
     * Only those to change. `null` removes one. Few can be changed, and none that logs in. If unsafe, all
     * can.
     */
    headers?: Record<string, string | null>;
  }

  interface ResponseChanges {
    /** The whole new body. */
    body: Json | object;
  }

  interface EventChanges {
    name?: string;
    /** The whole new data. */
    data?: Json | object;
  }

  interface OpChanges {
    /** The whole new data. */
    data: Json | object;
  }

  interface Allow { readonly action: "allow" }
  interface Drop { readonly action: "drop" }
  interface Respond { readonly action: "respond" }
  interface Modify<Changes> { readonly action: "modify"; readonly changes: Changes }

  /** Returning nothing is the same as `allow()`. */
  type HttpResult<Changes> = Allow | Drop | Respond | Modify<Changes> | void;
  type GatewayResult<Changes> = Allow | Drop | Modify<Changes> | void;

  /** Runs once, before anything else. Takes 1 second at most. */
  type OnStart = () => void | Promise<void>;
  /** Runs when the plugin is turned off or loaded again. May not run when pawcord ends. */
  type OnStop = () => void;
  /** Runs for 250 ms at most, and 2 seconds with all it awaits. */
  type OnRequest = (req: ApiRequest) =>
    HttpResult<RequestChanges> | Promise<HttpResult<RequestChanges>>;
  /** For answers with status 200 and JSON. Same limits as `OnRequest`. */
  type OnResponse = (req: ApiRequest, body: any) =>
    HttpResult<ResponseChanges> | Promise<HttpResult<ResponseChanges>>;
  /** Runs for 25 ms at most, and can't be async: Phoenix's connection waits for it. */
  type OnDispatch = (event: DispatchEvent) => GatewayResult<EventChanges>;
  /** Same limits as `OnDispatch`. */
  type OnClientOp = (op: ClientOp) => GatewayResult<OpChanges>;

  interface FetchOptions {
    method?: "GET" | "HEAD" | "POST";
    headers?: Record<string, string>;
    body?: string;
  }

  interface FetchResponse {
    readonly status: number;
    readonly headers: Readonly<Record<string, string>>;
    readonly text: string;
    json(): any;
  }

  interface Toast {
    /** Required. Cut after 80 characters. */
    title: string;
    /** Follows the title on the same line. Cut after 200 characters. */
    body?: string;
    /** `info` if absent. Phoenix has no look of its own for `warn`: it is a plain one that starts with "Warning:". */
    level?: "info" | "success" | "warn" | "error";
    /** 5000 if absent. From 1000 to 15000; others are brought into that range. */
    durationMs?: number;
  }

  interface Channel {
    readonly id: string;
    /** `null` for direct messages. */
    readonly name: string | null;
    /** Discord's number, such as 0 for text and 2 for voice. */
    readonly type: number;
    readonly guildId: string | null;
  }

  interface Guild {
    readonly id: string;
    readonly name: string;
  }

  interface User {
    readonly id: string;
    /** The one that Phoenix shows, but not a nickname of a server. */
    readonly name: string;
    readonly username: string;
    readonly bot: boolean;
  }

  interface VoiceState {
    readonly userId: string;
    readonly channelId: string;
    /** `null` in a call. */
    readonly guildId: string | null;
    readonly selfMute: boolean;
    readonly selfDeaf: boolean;
    /** By a moderator. */
    readonly serverMute: boolean;
    readonly serverDeaf: boolean;
    /** Only listens, on a stage. */
    readonly suppressed: boolean;
    readonly video: boolean;
    readonly streaming: boolean;
  }

  interface Activity {
    /** Discord's number: 0 playing, 1 streaming, 2 listening, 3 watching, 4 a status of the user's own, 5 competing. */
    readonly type: number;
    readonly name: string;
    readonly details: string | null;
    /** For type 4, this is the text. */
    readonly state: string | null;
  }

  interface Presence {
    readonly userId: string;
    readonly status: "online" | "idle" | "dnd" | "offline";
    /** 8 at most. */
    readonly activities: readonly Activity[];
  }

  interface CommandContext {
    /** Without the `/`, in small letters. */
    readonly name: string;
    /** Everything behind the name, trimmed. */
    readonly args: string;
    readonly channelId: string;
    /** The request with which Phoenix wanted to send the command. */
    readonly req: ApiRequest;
    /**
     * Shows a text that only this user sees: as a message in the channel with the permission `inject_events`, or
     * else, or if that is not possible, as a toast. Works later too. `false` if it could not be shown.
     */
    reply(text: unknown): boolean;
  }

  interface Command {
    /** 1 to 32 of a-z, 0-9, `-` and `_`. */
    name: string;
    /** For the list of `enableHelp`. Cut after 100 characters. */
    description?: string;
    /**
     * Same limits as `OnRequest`. The command is never sent, also if this fails, unless it returns `allow()` or
     * `modify(...)`.
     */
    run(ctx: CommandContext): unknown;
  }

  interface SettingText {
    /** The name on the plugin's page. */
    readonly label: string;
    readonly description?: string;
  }

  /** The same keys as below `[settings.<key>]` in the manifest. */
  type Setting = SettingText & (
    | { readonly type: "bool"; readonly default: boolean }
    /** `multiline` says that the text may have several lines. */
    | { readonly type: "string"; readonly default: string; readonly multiline?: boolean }
    /** `step` is how far a click on - or + goes, 1 if absent. */
    | {
        readonly type: "number";
        readonly default: number;
        readonly min?: number;
        readonly max?: number;
        readonly step?: number;
      }
    | { readonly type: "select"; readonly default: string; readonly options: readonly string[] }
    /** Such as `"#1b1420"`. `options` are the colours that the page offers; any other can be set too. */
    | { readonly type: "color"; readonly default: string; readonly options?: readonly string[] }
    /** Of texts. Whole numbers that the user writes, such as ids without quotes, become texts too. */
    | { readonly type: "list"; readonly default: readonly string[] }
  );

  interface Log {
    (...parts: unknown[]): void;
  }

  interface Api {
    readonly settings: {
      /**
       * The user's value, or the default. Throws if neither the manifest nor `defineSettings` has such a
       * setting.
       */
      get(key: string): any;
      /** Runs when the user changes the setting while the plugin runs. */
      onChange(key: string, listener: (value: any, before: any) => void): void;
    };
    /** Kept over restarts, for this plugin only. Holds 1 MB. */
    readonly storage: {
      get(key: string): any;
      set(key: string, value: Json | object): void;
      delete(key: string): void;
    };
    readonly gateway: {
      /**
       * Sends Phoenix an event that Discord never sent. Nobody else sees it.
       * Needs the permission `inject_events`. Throws before Phoenix is connected.
       */
      inject(event: string, data: Json | object): void;
      /**
       * Sends up to 100 events at once, in this order, twice a second at most. If one of them is wrong, none is
       * sent. Needs the permission `inject_events`.
       */
      injectAll(events: readonly { event: string; data: Json | object }[]): void;
    };
    readonly http: {
      /** Only over HTTPS, only to `allowed_hosts`. Redirects are not followed. */
      fetch(url: string | URL, options?: FetchOptions): Promise<FetchResponse>;
    };
    readonly ui: {
      /**
       * Shows a short message over Phoenix's window, one after the other with those of other plugins. Throws if
       * something in it is wrong. `false` if it was left out: 5 in 10 seconds is the most. `true` does not promise
       * that it is seen, such as while toasts are not available in this Phoenix.
       */
      toast(toast: Toast): boolean;
    };
    readonly state: {
      /** `null` before Phoenix has logged in. Needs the permission `current_user`. */
      currentUserId(): string | null;
      /** These need the permission `names`. `null` for what Phoenix has not been told about in this session. */
      channel(id: string): Channel | null;
      guild(id: string): Guild | null;
      user(id: string): User | null;
      /** These two need the permission `voice`. `null` if the user is in no voice channel that Phoenix knows of. */
      voiceState(userId: string): VoiceState | null;
      /** The ids of those in the channel. */
      voiceChannelUsers(channelId: string): string[];
      /** Needs the permission `presence`. `null` if Discord has not told Phoenix anything about the user. */
      presence(userId: string): Presence | null;
    };
    /** These need the interest `requests = [{ method = "POST", path = "/channels/*\/messages", body = true }]`. */
    readonly commands: {
      /**
       * Runs a function for messages that are `/<name> ...`. `onRequest` is not called for them, and does not have to
       * be exported. Throws if this or another plugin has a command of the same name.
       */
      register(command: Command): void;
      /**
       * Adds a command that lists the commands of all plugins, `/pawcord` if no name is given. `false` if another
       * plugin has the same list already.
       */
      enableHelp(name?: string): boolean;
    };
    /**
     * To pawcord's window and `pawcord.log`, with the plugin's id. Objects are written as JSON. Colours such
     * as `"\x1b[32mgreen\x1b[0m"` show in the window. 50 lines a second, all levels together.
     *
     * `console.debug`, `info`, `warn` and `error` are the same functions, and `console.log` is `info`.
     */
    readonly log: {
      readonly debug: Log;
      readonly info: Log;
      readonly warn: Log;
      readonly error: Log;
    };
  }
}

declare const pawcord: Pawcord.Api;

// As in a browser. An editor that knows those of a browser takes them instead.
interface URLSearchParams {
  readonly size: number;
  append(name: string, value: string): void;
  delete(name: string, value?: string): void;
  get(name: string): string | null;
  getAll(name: string): string[];
  has(name: string, value?: string): boolean;
  set(name: string, value: string): void;
  sort(): void;
  forEach(run: (value: string, name: string, all: URLSearchParams) => void, self?: any): void;
  entries(): IterableIterator<[string, string]>;
  keys(): IterableIterator<string>;
  values(): IterableIterator<string>;
  [Symbol.iterator](): IterableIterator<[string, string]>;
  toString(): string;
}
interface URL {
  href: string;
  readonly origin: string;
  protocol: string;
  username: string;
  password: string;
  host: string;
  hostname: string;
  port: string;
  pathname: string;
  search: string;
  readonly searchParams: URLSearchParams;
  hash: string;
  toString(): string;
  toJSON(): string;
}
declare var URLSearchParams: typeof globalThis extends { onmessage: any; URLSearchParams: infer Known } ? Known : {
  prototype: URLSearchParams;
  new (init?: string | Iterable<readonly [string, string]> | Record<string, string>): URLSearchParams;
};
declare var URL: typeof globalThis extends { onmessage: any; URL: infer Known } ? Known : {
  prototype: URL;
  new (url: string | URL, base?: string | URL): URL;
  canParse(url: string | URL, base?: string | URL): boolean;
  /** `null` instead of an error. */
  parse(url: string | URL, base?: string | URL): URL | null;
};
/** Base64 to a text with one character for each byte. */
declare function atob(data: string): string;
/** Throws for characters after U+00FF. */
declare function btoa(data: string): string;

/**
 * Declares settings in the script instead of the manifest. Call it once, outside of functions, before the first
 * `pawcord.settings.get`. If the manifest has a setting of the same name, that one counts.
 *
 *   export const settings = defineSettings({
 *     shortest: { type: "number", label: "Shortest message", default: 5, min: 1 },
 *   });
 */
declare function defineSettings<const Settings extends Readonly<Record<string, Pawcord.Setting>>>(
  settings: Settings,
): Settings;

/**
 * Runs the function once, after so many milliseconds: from 50 to about 25 days. It may take 250 ms. A plugin can
 * have 50 timers at once, and all end with the script.
 */
declare function setTimeout<Args extends unknown[]>(run: (...args: Args) => void, ms?: number, ...args: Args): number;
/** Runs it again and again. */
declare function setInterval<Args extends unknown[]>(run: (...args: Args) => void, ms?: number, ...args: Args): number;
declare function clearTimeout(id: number | undefined): void;
declare function clearInterval(id: number | undefined): void;

/** Lets it pass unchanged. */
declare function allow(): Pawcord.Allow;
/** Lets it pass with changes. */
declare function modify<Changes>(changes: Changes): Pawcord.Modify<Changes>;
/** Answers Phoenix right here. In `onRequest`, Discord never hears of the request. */
declare function respond(
  status: number,
  body?: Pawcord.Json | object,
  headers?: Record<string, string>,
): Pawcord.Respond;
/** Phoenix sees a broken connection, or never sees the event. */
declare function drop(): Pawcord.Drop;
