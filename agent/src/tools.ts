// Werkzeuge für das Modell und die festen Regeln, wann vorher ein Mensch gefragt wird.
import type { Shot } from "./daemon.ts";
import { Items } from "./partial.ts";
import type { Call, Listen, Tool } from "./provider.ts";

/** `safe` fragt bei allem Kritischen. `full` fragt nur noch bei Zerstörerischem und bei Geld. */
export type Access = "safe" | "full";

/** Ein geprüfter Aufruf. Mit `error` war er unbrauchbar, der Text geht dann an das Modell. */
export type Step = {
  /** Für Menschen, im Terminal und in der Rückfrage. */
  label: string;
  error?: string;
  /** Warum vorher gefragt wird. Ohne Grund läuft der Schritt sofort. */
  ask?: string;
  /** Stelle eines Klicks, damit der Zeiger sie bei der Rückfrage zeigen kann. */
  at?: [number, number];
  /** Aufrufe an den Daemon, der Reihe nach. */
  run?: [method: string, params: object][];
  seconds?: number;
  /** Läuft, nachdem der Schritt wirklich ausgeführt wurde. */
  done?: () => void;
};

/** Pixel, oder mit `grid` Teile der Bildbreite und -höhe. */
const point = (grid?: number) => ({
  x: { type: "integer", description: grid ? `From 0 at the left edge of the screenshot to ${grid} at the right edge` : "Pixels from the left edge of the screenshot" },
  y: { type: "integer", description: grid ? `From 0 at the top edge of the screenshot to ${grid} at the bottom edge` : "Pixels from the top edge of the screenshot" },
});
const CRITICAL = {
  type: "boolean",
  description: "true if this call sends or submits something to others, publishes, buys, deletes, overwrites, installs, runs a command, "
    + "changes settings or permissions, or cannot easily be undone. The user is then asked first. If you are not sure: true.",
};

const action = (name: string, description: string, properties: object) => ({
  type: "object", description, additionalProperties: false, required: ["action", ...Object.keys(properties)],
  properties: { action: { type: "string", enum: [name] }, ...properties },
});

const actions = (grid?: number) => [
  action("click", "Click at one point.", {
    target: { type: "string", description: "What is at this point, with its visible label, for example: button Speichern" },
    ...point(grid),
    kind: { type: "string", enum: ["left", "double", "triple", "right", "middle"] },
    critical: CRITICAL,
  }),
  action("scroll", "Turn the mouse wheel over one point.", {
    ...point(grid),
    direction: { type: "string", enum: ["up", "down", "left", "right"] },
    amount: { type: "integer", minimum: 1, maximum: 30, description: "Wheel clicks. 5 is about half a page." },
  }),
  action("key", "Press one key or shortcut, for example Enter, Tab, Escape, BackSpace, PageDown, super, ctrl+l or ctrl+shift+t.", {
    keys: { type: "string" }, critical: CRITICAL,
  }),
  action("type", "Click a text field and paste text into it, both in one action. Does not press Enter.", {
    target: { type: "string", description: "Where the text goes, with its visible label, for example: field E-Mail" },
    ...point(grid),
    replace: { type: "boolean", description: "true replaces what is in the field, false adds to it" },
    text: { type: "string" },
    terminal: { type: "boolean", description: "true if the text goes into a terminal window" },
    critical: CRITICAL,
  }),
  action("wait", "Wait, for example while a page loads.", { seconds: { type: "integer", minimum: 1, maximum: 10 } }),
];

/** Ein einziges Werkzeug mit einer Liste. Mehrere Aufrufe in einer Antwort schickt Gemini nie und DeepSeek nur manchmal. */
export const toolbox = (grid?: number): Tool[] => [{
  name: "act",
  description: "Carry out one or more actions, in this order. Stops at the first one that fails. A new screenshot follows after the last one.",
  parameters: {
    type: "object", required: ["actions"], additionalProperties: false,
    properties: { actions: { type: "array", minItems: 1, items: { anyOf: actions(grid) } } },
  },
}];

/** Macht aus einem Aufruf von `act` einzelne Aktionen mit derselben ID. */
export function unpack(call: Call): Call[] {
  if (call.name !== "act") return [call];
  const list = (call.args as { actions?: unknown } | null | undefined)?.actions;
  if (!Array.isArray(list) || !list.length) return [{ ...call, args: undefined }];
  return list.map((item) => single(call.id, item));
}

function single(id: string, item: unknown): Call {
  if (typeof item !== "object" || item === null) return { id, name: "act", args: undefined };
  const { action, ...args } = item as Record<string, unknown>;
  return { id, name: String(action), args };
}

/**
 * Wie `unpack`, aber für eine Antwort, die noch ankommt: liefert jede Aktion, sobald sie vollständig ist. Ruft das
 * Modell etwas anderes auf als `act`, wartet ab da alles auf die ganze Antwort, damit die Reihenfolge stimmt.
 */
export function unpacker(): (...piece: Parameters<Listen>) => Call[] {
  const lists = new Map<string, Items>();
  let foreign = false;
  return (id, name, piece) => {
    foreign ||= name !== "act";
    if (foreign) return [];
    if (!lists.has(id)) lists.set(id, new Items("actions"));
    return lists.get(id)!.push(piece).map((item) => single(id, item));
  };
}

const CLICKS: Record<string, [string, string, number]> = {
  left: ["Click", "left", 1], double: ["Double-click", "left", 2], triple: ["Triple-click", "left", 3],
  right: ["Right-click", "right", 1], middle: ["Middle-click", "middle", 1],
};
const WHEEL: Record<string, [number, number]> = { up: [0, -1], down: [0, 1], left: [-1, 0], right: [1, 0] };

const any = (...parts: RegExp[]) => new RegExp(parts.map((part) => part.source).join("|"), "i");

/** Beschriftungen, bei denen auch mit vollem Zugriff gefragt wird: Es geht etwas verloren oder es kostet Geld. */
const DESTRUCTIVE = any(
  /löschen|entfernen|papierkorb|leeren|verwerfen|überschreiben|zurücksetzen|formatieren|kündigen|deinstallieren/,
  /bestellen|bezahlen|überweisen|\b(kaufen|buchen)\b/,
  /\b(delete|remove|erase|wipe|trash|discard|overwrite|reset|uninstall|buy|purchase|order|pay|checkout|transfer)\b/,
  // Das Menü „Format“ einer Textverarbeitung ist harmlos, der Knopf nicht.
  /\bformat\s+(disk|drive|partition|volume|usb|sd)\b|^\W*(button|knopf|schaltfläche)?\W*format\W*$/,
);

/** Dazu kommt ohne vollen Zugriff, was andere erreicht. Das Modell stuft solche Klicks nicht zuverlässig als kritisch ein. */
const TARGETS = any(
  DESTRUCTIVE,
  /installieren|senden\b|schicken\b|einreichen|veröffentlichen|freigeben|\b(posten|teilen)\b/,
  /\b(send|submit|publish|share|install)\b/,
);

/** Sagt nichts darüber, was passiert. Mit vollem Zugriff zählt dann, ob das Modell den Klick für kritisch hält. */
const VAGUE = /^\W*(button|knopf|schaltfläche)?\W*(ok|okay|yes|ja|confirm|bestätigen|continue|weiter|fortfahren|proceed|apply|anwenden|allow|erlauben)\W*$/i;

/** Befehle, bei denen immer gefragt wird, auch wenn das Modell kein Terminal gemeldet hat. */
const COMMANDS = any(
  /\b(sudo|doas|pkexec|mkfs|wipefs|shred|shutdown|reboot|poweroff|systemctl|killall|pkill|userdel|usermod|crontab)\b/,
  /\brm\s+\S|\bdd\s+\w+=|\bch(mod|own)\s|\bfind\b.*\s-(delete|exec|ok)|\bmv\b.*\s\/dev\/|\bkill\s+-?\d/,
  /\bgit\s+(push|reset|clean|restore|checkout\s+(--|\.)|branch\s+-d|stash\s+(drop|clear))/,
  /\b(apt|apt-get|dnf|pacman|snap|flatpak|pip3?|npm|cargo|docker|podman)\b.*\s(remove|purge|uninstall|autoremove|prune|rm|rmi|-R\w*)\b/,
  /\b(drop\s+(table|database|schema)|delete\s+from|truncate\s+table)\b/,
  // Was hier läuft, ist im Text nicht zu sehen.
  /\|\s*(sudo\s+)?((ba|z|da|fi|k)?sh|python3?|perl|node)\b|\bbase64\s+(-d|--decode)|\beval\s|>\s*\/(dev|etc)\//,
);

/** Rechnet Stellen im Bild in Pixel des Bildschirms um. Was außerhalb liegt, wird zu NaN und damit abgelehnt. */
export function pixels(call: Call, grid: number | undefined, shot: Pick<Shot, "width" | "height" | "image_width" | "image_height">): Call {
  if (typeof call.args !== "object" || call.args === null) return call;
  const args = { ...call.args } as Record<string, unknown>;
  for (const [axis, size, shown] of [["x", shot.width, shot.image_width], ["y", shot.height, shot.image_height]] as const) {
    const value = args[axis];
    if (typeof value !== "number") continue;
    if (value < 0 || (grid ? value > grid : value >= shown)) args[axis] = NaN;
    // Der äußerste Wert meint noch das letzte Pixel.
    else if (grid) args[axis] = Math.min(Math.round(value * size / grid), size - 1);
    // Ein Pixel im kleinen Bild steht für eine Fläche, gemeint ist ihre Mitte.
    else args[axis] = Math.floor((value + 0.5) * size / shown);
  }
  return { ...call, args };
}

/**
 * Übersetzt Aufrufe in Schritte für den Daemon. Geplant wird eine ganze Liste, bevor der erste Schritt läuft. Was nur
 * geplant war und dann ausfiel, darf hier deshalb nie als geschehen gelten.
 */
export function planner(access: Access = "safe") {
  const full = access === "full";
  /** Texte, die in einem Terminal stehen können, ohne dass ein Enter sie ausgeführt hat. */
  let typed: { text: string }[] = [];
  /** Ob die letzte Stelle, an der wirklich geklickt oder getippt wurde, das Terminal war. */
  let inside = false;
  /** Dort liegt nach allem bisher Geplanten der Fokus, und dort lag er nach dem letzten Schritt, der wirklich lief. */
  let focus: Step["at"], clicked: Step["at"];
  let planned = 0, ran = 0;

  return {
    /** Eine neue Antwort des Modells beginnt. Lief die letzte nicht ganz durch, weiß niemand, wo der Fokus liegt. */
    begin() {
      if (planned !== ran) [clicked, inside] = [undefined, false];
      focus = clicked;
      planned = ran = 0;
    },
    plan({ name, args }: Call): Step {
      const step = describe(name, args), { done } = step;
      // Wo erst jemand zustimmen musste, wird nicht noch einmal geklickt, nur weil das Modell die Stelle weglässt.
      const at = focus = step.ask ? undefined : step.at;
      planned++;
      return {
        ...step,
        done: () => {
          done?.();
          ran++;
          clicked = at;
          if (step.at) inside = name === "type" && Boolean((args as { terminal?: unknown }).terminal);
        },
      };
    },
  };

  function describe(name: string, args: unknown): Step {
    if (typeof args !== "object" || args === null) return { label: name, error: "The arguments are not a valid JSON object." };
    const a = { ...args } as Record<string, any>;
    // Nach einem Klick ins Feld lässt das Modell die Stelle beim Schreiben gern weg.
    if (name === "type" && a.x === undefined && a.y === undefined && focus) [a.x, a.y] = focus;
    if (["click", "scroll", "type"].includes(name)) {
      if (!Number.isFinite(a.x) || !Number.isFinite(a.y)) return { label: name, error: "x and y must both be numbers inside the screenshot. Say where on it this is." };
      a.x = Math.round(a.x), a.y = Math.round(a.y);
    }
    // Fehlt die Angabe, zählt der Schritt als kritisch.
    const flagged = a.critical === false ? undefined : "The model marks this as critical.";
    // Ohne Beschriftung greifen die festen Regeln nicht, dann entscheidest du. Den Aufruf abzuweisen hilft nicht:
    // Das Modell lässt sie etwa bei jedem vierten kritischen Klick weg und schickt danach oft genau dasselbe wieder.
    const place = a.target ? short(String(a.target), 60) : "an unnamed spot";
    const unnamed = a.target ? undefined : "The model does not say what is there.";

    switch (name) {
      case "click": {
        const { x, y } = a;
        const [verb, button, count] = CLICKS[a.kind] ?? CLICKS.left;
        const target = String(a.target ?? "");
        const rule = (full ? DESTRUCTIVE : TARGETS).test(target) ? "This may be hard to undo." : undefined;
        const unclear = full ? (!target || VAGUE.test(target)) && flagged || undefined : unnamed ?? flagged;
        return {
          label: `${verb} on ${place} at ${x},${y}`, at: [x, y], ask: rule ?? unclear,
          run: [["input.pointer", { action: "click", x, y, button, count }]],
        };
      }
      case "scroll": {
        const { x, y, direction, amount } = a;
        if (!WHEEL[direction]) return { label: name, error: "direction must be up, down, left or right." };
        const [dx, dy] = WHEEL[direction];
        return { label: `Scroll ${direction} ${amount}x`, run: [["input.pointer", { action: "scroll", x, y, dx: dx * amount, dy: dy * amount }]] };
      }
      case "key": {
        // Der Daemon kennt auch Namen wie `Control_L`.
        const keys = String(a.keys).toLowerCase().split("+").map((key) => key.trim().replace(/_[lr]$/, ""));
        const has = (...names: string[]) => names.some((key) => keys.includes(key));
        const enter = has("enter", "return", "kp_enter", "iso_enter", "linefeed"), ctrl = has("ctrl", "control", "strg"), alt = has("alt", "option");
        // Auch diese drei schicken in einer Shell die Zeile ab.
        const runs = enter || ctrl && has("j", "m", "o");
        const lines = [...typed], command = lines.map(({ text }) => text).join(" ");
        let rule: string | undefined;
        if (full) {
          if (runs && COMMANDS.test(command)) rule = `Runs in the terminal: ${short(command, 200)}`;
          else if (has("delete", "del", "kp_delete") && (flagged || has("shift"))) rule = "This often deletes something.";
        } else if (runs && command) rule = `Runs in the terminal: ${short(command, 200)}`;
        else if (has("delete", "del", "kp_delete")) rule = "This often deletes something.";
        else if (enter && ctrl) rule = "This often sends something.";
        else if (alt && has("f4") || ctrl && has("q")) rule = "This closes a program.";
        else if (alt && has("f2")) rule = "This opens a prompt that runs commands.";
        // Erst nach dem Ausführen vergessen, sonst käme ein abgelehntes Enter beim zweiten Versuch durch. Und nur, was
        // davor getippt war: Der Text dahinter ist schon geplant, steht dann aber noch im Terminal. Ein Enter in einem
        // anderen Fenster hat ihn auch nicht ausgeführt.
        const done = enter ? () => { if (inside) typed = typed.filter((line) => !lines.includes(line)); } : undefined;
        return { label: `Press ${a.keys}`, ask: rule ?? (full ? undefined : flagged), run: [["input.key", { keys: a.keys }]], done };
      }
      case "type": {
        const { x, y } = a, text = String(a.text);
        if (a.terminal) typed.push({ text });
        let rule: string | undefined;
        if (COMMANDS.test(text)) rule = "The text contains a command that can change a lot.";
        else if (!full && a.terminal && /[\r\n]/.test(text)) rule = "A line break can run the command in the terminal right away.";
        const run: Step["run"] = [["input.pointer", { action: "click", x, y }]];
        if (a.replace && !a.terminal) run.push(["input.key", { keys: "ctrl+a" }]);
        run.push(["input.text", { text: a.text, paste_keys: a.terminal ? "ctrl+shift+v" : "ctrl+v" }]);
        return { label: `Type into ${place}: ${short(text, 100)}`, at: [x, y], ask: rule ?? (full ? undefined : unnamed ?? flagged), run };
      }
      case "wait": {
        const seconds = Math.min(Math.max(Number(a.seconds) || 1, 1), 10);
        return { label: `Wait ${seconds} s`, seconds };
      }
      default:
        return { label: name, error: `There is no action named ${name}.` };
    }
  }
}

/** Anfang und Ende in einer Zeile. Was fehlt, wird genannt, damit niemand etwas Ungesehenes erlaubt. */
export function short(text: string, max: number): string {
  const line = text.trim().replace(/\s+/g, " ");
  if (line.length <= max) return `“${line}”`;
  const half = Math.floor(max / 2);
  return `“${line.slice(0, half)} […] ${line.slice(-half)}” (${text.length} characters)`;
}
