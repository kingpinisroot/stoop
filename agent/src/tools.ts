// Tools for the model and the fixed rules for when a human is asked first.
import type { Shot } from "./daemon.ts";
import { Items } from "./partial.ts";
import type { Call, Listen, Tool } from "./provider.ts";

/** `safe` asks for anything critical. `full` only asks for destructive things and money. */
export type Access = "safe" | "full";

/** A checked call. With `error` it was unusable, the text then goes to the model. */
export type Step = {
  /** For humans, in the terminal and in the approval prompt. */
  label: string;
  error?: string;
  /** Why it asks first. Without a reason the step runs right away. */
  ask?: string;
  /** Spot of a click, so the pointer can show it in the approval prompt. */
  at?: [number, number];
  /** Calls to the daemon, in order. */
  run?: [method: string, params: object][];
  seconds?: number;
  /** Runs after the step was actually carried out. */
  done?: () => void;
};

/** Pixels, or with `grid` parts of the picture width and height. */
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

/** One single tool with a list. Gemini never sends several calls in one answer, and DeepSeek only sometimes. */
export const toolbox = (grid?: number): Tool[] => [{
  name: "act",
  description: "Carry out one or more actions, in this order. Stops at the first one that fails. A new screenshot follows after the last one.",
  parameters: {
    type: "object", required: ["actions"], additionalProperties: false,
    properties: { actions: { type: "array", minItems: 1, items: { anyOf: actions(grid) } } },
  },
}];

/** Turns one call of `act` into single actions with the same ID. */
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
 * Like `unpack`, but for an answer that is still arriving: returns each action as soon as it is complete.
 * If the model calls something other than `act`, from then on everything waits for the whole answer, so that
 * the order is right.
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

/** Labels that are asked about even with full access: something gets lost or it costs money. */
const DESTRUCTIVE = any(
  /löschen|entfernen|papierkorb|leeren|verwerfen|überschreiben|zurücksetzen|formatieren|kündigen|deinstallieren/,
  /bestellen|bezahlen|überweisen|\b(kaufen|buchen)\b/,
  /\b(delete|remove|erase|wipe|trash|discard|overwrite|reset|uninstall|buy|purchase|order|pay|checkout|transfer)\b/,
  // The "Format" menu of a word processor is harmless, the button is not.
  /\bformat\s+(disk|drive|partition|volume|usb|sd)\b|^\W*(button|knopf|schaltfläche)?\W*format\W*$/,
);

/** On top of that, without full access, anything that reaches others is asked about. The model does not
 * reliably rate such clicks as critical. */
const TARGETS = any(
  DESTRUCTIVE,
  /installieren|senden\b|schicken\b|einreichen|veröffentlichen|freigeben|\b(posten|teilen)\b/,
  /\b(send|submit|publish|share|install)\b/,
);

/** Says nothing about what happens. With full access, whether the model considers the click critical then
 * counts. */
const VAGUE = /^\W*(button|knopf|schaltfläche)?\W*(ok|okay|yes|ja|confirm|bestätigen|continue|weiter|fortfahren|proceed|apply|anwenden|allow|erlauben)\W*$/i;

/** Commands that are always asked about, even if the model did not report a terminal. */
const COMMANDS = any(
  /\b(sudo|doas|pkexec|mkfs|wipefs|shred|shutdown|reboot|poweroff|systemctl|killall|pkill|userdel|usermod|crontab)\b/,
  /\brm\s+\S|\bdd\s+\w+=|\bch(mod|own)\s|\bfind\b.*\s-(delete|exec|ok)|\bmv\b.*\s\/dev\/|\bkill\s+-?\d/,
  /\bgit\s+(push|reset|clean|restore|checkout\s+(--|\.)|branch\s+-d|stash\s+(drop|clear))/,
  /\b(apt|apt-get|dnf|pacman|snap|flatpak|pip3?|npm|cargo|docker|podman)\b.*\s(remove|purge|uninstall|autoremove|prune|rm|rmi|-R\w*)\b/,
  /\b(drop\s+(table|database|schema)|delete\s+from|truncate\s+table)\b/,
  // What runs here is not visible in the text.
  /\|\s*(sudo\s+)?((ba|z|da|fi|k)?sh|python3?|perl|node)\b|\bbase64\s+(-d|--decode)|\beval\s|>\s*\/(dev|etc)\//,
);

/** Converts positions in the picture into pixels of the screen. What lies outside becomes NaN and is
 * rejected that way. */
export function pixels(call: Call, grid: number | undefined, shot: Pick<Shot, "width" | "height" | "image_width" | "image_height">): Call {
  if (typeof call.args !== "object" || call.args === null) return call;
  const args = { ...call.args } as Record<string, unknown>;
  for (const [axis, size, shown] of [["x", shot.width, shot.image_width], ["y", shot.height, shot.image_height]] as const) {
    const value = args[axis];
    if (typeof value !== "number") continue;
    if (value < 0 || (grid ? value > grid : value >= shown)) args[axis] = NaN;
    // The outermost value still means the last pixel.
    else if (grid) args[axis] = Math.min(Math.round(value * size / grid), size - 1);
    // One pixel in the small picture stands for an area, the model means its center.
    else args[axis] = Math.floor((value + 0.5) * size / shown);
  }
  return { ...call, args };
}

/**
 * Translates calls into steps for the daemon. A whole list is planned before the first step runs. What was
 * only planned and then dropped must therefore never count as done here.
 */
export function planner(access: Access = "safe") {
  const full = access === "full";
  /** Texts that can be in a terminal without Enter having run them. */
  let typed: { text: string }[] = [];
  /** Whether the last spot that was really clicked or typed in was the terminal. */
  let inside = false;
  /** The focus is there after everything planned so far, and it was there after the last step that really ran. */
  let focus: Step["at"], clicked: Step["at"];
  let planned = 0, ran = 0;

  return {
    /** A new answer of the model begins. If the last one did not run to the end, nobody knows where the focus
     * is. */
    begin() {
      if (planned !== ran) [clicked, inside] = [undefined, false];
      focus = clicked;
      planned = ran = 0;
    },
    plan({ name, args }: Call): Step {
      const step = describe(name, args), { done } = step;
      // If someone had to approve the spot, it is not clicked again just because the model leaves it out.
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
    // After a click into a field, the model likes to leave out the spot when typing.
    if (name === "type" && a.x === undefined && a.y === undefined && focus) [a.x, a.y] = focus;
    if (["click", "scroll", "type"].includes(name)) {
      if (!Number.isFinite(a.x) || !Number.isFinite(a.y)) return { label: name, error: "x and y must both be numbers inside the screenshot. Say where on it this is." };
      a.x = Math.round(a.x), a.y = Math.round(a.y);
    }
    // If the entry is missing, the step counts as critical.
    const flagged = a.critical === false ? undefined : "The model marks this as critical.";
    // Without a label the fixed rules do not apply, then you decide. Rejecting the call does not help:
    // The model leaves it out on about every fourth critical click and then often sends exactly the same again.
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
        // The daemon also knows names like `Control_L`.
        const keys = String(a.keys).toLowerCase().split("+").map((key) => key.trim().replace(/_[lr]$/, ""));
        const has = (...names: string[]) => names.some((key) => keys.includes(key));
        const enter = has("enter", "return", "kp_enter", "iso_enter", "linefeed"), ctrl = has("ctrl", "control", "strg"), alt = has("alt", "option");
        // These three also submit the line in a shell.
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
        // Forget only after running, otherwise a declined Enter would get through on the second try. And only
        // what was typed before: the text after it is already planned, but then still sits in the terminal. An
        // Enter in another window did not run it either.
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

/** Beginning and end in one line. What is missing is named, so nobody allows something unseen. */
export function short(text: string, max: number): string {
  const line = text.trim().replace(/\s+/g, " ");
  if (line.length <= max) return `“${line}”`;
  const half = Math.floor(max / 2);
  return `“${line.slice(0, half)} […] ${line.slice(-half)}” (${text.length} characters)`;
}
