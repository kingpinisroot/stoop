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
  /** Spot of a click or where a drag begins, so the pointer can show it in the approval prompt. */
  at?: [number, number];
  /** Where a drag ends. */
  to?: [number, number];
  /** Runs only once the whole reply is there. What is held must not stay down because the rest of it got lost. */
  waits?: boolean;
  /** Calls to the daemon, in order. */
  run?: [method: string, params: object][];
  seconds?: number;
  /** Runs after the step was actually carried out. */
  done?: () => void;
};

/** Pixels, or with `grid` parts of the picture width and height. */
const point = (grid?: number, before = "") => ({
  [`${before}x`]: { type: "integer", description: grid ? `From 0 at the left edge of the screenshot to ${grid} at the right edge` : "Pixels from the left edge of the screenshot" },
  [`${before}y`]: { type: "integer", description: grid ? `From 0 at the top edge of the screenshot to ${grid} at the bottom edge` : "Pixels from the top edge of the screenshot" },
});
const CRITICAL = {
  type: "boolean",
  description: "true if this call sends or submits something to others, publishes, buys, deletes, overwrites, installs, runs a command, "
    + "changes settings or permissions, or cannot easily be undone. The user is then asked first. If you are not sure: true.",
};

const MODIFIERS = {
  type: "array", items: { type: "string", enum: ["ctrl", "shift", "alt", "super"] },
  description: "Keys that are down meanwhile, for example ctrl to add to a selection or shift to extend it. Leave it out if there are none.",
};

const action = (name: string, description: string, properties: object, optional: object = {}) => ({
  type: "object", description, additionalProperties: false, required: ["action", ...Object.keys(properties)],
  properties: { action: { type: "string", enum: [name] }, ...properties, ...optional },
});

const actions = (grid?: number) => [
  action("click", "Click at one point.", {
    target: { type: "string", description: "What is at this point, with its visible label, for example: button Speichern" },
    ...point(grid),
    kind: { type: "string", enum: ["left", "double", "triple", "right", "middle"] },
    critical: CRITICAL,
  }, { modifiers: MODIFIERS }),
  action("drag", "Press the left mouse button at one point, move to another one and let go there. For files, sliders, windows, tabs and selecting text or an area.", {
    target: { type: "string", description: "What is dragged, with its visible label, for example: file bericht.pdf" },
    ...point(grid),
    to_target: { type: "string", description: "What is at the point where it is dropped, for example: folder Archiv" },
    ...point(grid, "to_"),
    critical: CRITICAL,
  }, { modifiers: MODIFIERS }),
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
  action("hold", "Rarely needed: keep modifiers, arrow keys, space or a mouse button down until `release`, for at most 30 seconds. "
    + "`click` with modifiers and `drag` do that by themselves. No text can be entered meanwhile.", {
    keys: { type: "string", description: "For example ctrl, shift+alt, Down, mouse left, mouse right" }, critical: CRITICAL,
  }, { target: { type: "string", description: "Only for a mouse button: what is there" }, ...point(grid) }),
  action("release", "Let go of everything that `hold` keeps down.", { critical: CRITICAL }, {
    target: { type: "string", description: "Only for a mouse button that should first move somewhere else: what is there" }, ...point(grid),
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

/** Text that is dropped or middle-clicked into a terminal never went through the checks for typed text. */
const TERMINAL = /terminal|konsole|console|\bshell\b|kommandozeile|eingabeaufforderung|command (line|prompt)/i;

/** Dropping something there moves or copies it. The model does not reliably rate that as critical. */
const PLACES = /ordner|verzeichnis|laufwerk|schreibtisch|\b(folder|directory|drive|usb|desktop|datei|file|cloud|upload)/i;

/** The names under which the model and the daemon know the same key. */
const ALIASES: Record<string, string> = { control: "ctrl", strg: "ctrl", option: "alt", win: "super", windows: "super", meta: "super", cmd: "super" };
/** The daemon also knows names like `Control_L`. */
const split = (keys: string) => keys.toLowerCase().split("+").map((key) => key.trim().replace(/_[lr]$/, "")).map((key) => (Object.hasOwn(ALIASES, key) ? ALIASES[key] : key));
const HELD_BUTTON = /^(left|right|middle) button$/;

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
  const across = [shot.width, shot.image_width] as const, down = [shot.height, shot.image_height] as const;
  for (const [axis, [size, shown]] of [["x", across], ["y", down], ["to_x", across], ["to_y", down]] as const) {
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
  /** What the daemon keeps down right now, and what it will be after everything planned so far. */
  let held: string[] = [], holding: string[] = [];

  return {
    /** The daemon said what is held after the last step. After an error that is nothing. */
    sync(now: string[] = []) {
      held = now;
    },
    held: () => held,
    /** A new answer of the model begins. If the last one did not run to the end, nobody knows where the focus
     * is. */
    begin() {
      if (planned !== ran) [clicked, inside] = [undefined, false];
      focus = clicked;
      holding = [...held];
      planned = ran = 0;
    },
    plan({ name, args }: Call): Step {
      const step = describe(name, args), { done } = step;
      // To answer, you need the mouse. The daemon would let go of the button for that, and thereby drop what hangs on it.
      if (step.ask && held.some((name) => HELD_BUTTON.test(name))) {
        planned++;
        return { label: step.label, error: "The user would have to approve this, but that is not possible while a mouse button is held. Call `release` alone first, then use `drag`." };
      }
      // If someone had to approve the spot, it is not clicked again just because the model leaves it out.
      const at = focus = step.ask || !["click", "type"].includes(name) ? undefined : step.at;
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
    const axes = name === "drag" ? ["x", "y", "to_x", "to_y"] : ["click", "scroll", "type"].includes(name) ? ["x", "y"] : [];
    if (!axes.every((axis) => Number.isFinite(a[axis]))) {
      return { label: name, error: `${name === "drag" ? "x, y, to_x and to_y must all" : "x and y must both"} be numbers inside the screenshot. Say where on it this is.` };
    }
    for (const axis of axes) a[axis] = Math.round(a[axis]);
    const button_held = holding.find((name) => HELD_BUTTON.test(name));
    if (button_held && ["click", "drag", "type"].includes(name)) return { label: name, error: `The ${button_held} is still held. Call \`release\` first.` };
    if (name === "type" && holding.length) return { label: name, error: `Text cannot be entered while something is held (${holding.join(", ")}). Call \`release\` first.` };
    const modifiers: string[] = [a.modifiers ?? []].flat().map((key) => split(String(key))[0]);
    if (modifiers.some((key) => !["ctrl", "shift", "alt", "super"].includes(key))) return { label: name, error: "modifiers can only be ctrl, shift, alt and super." };
    const down = [...new Set([...holding, ...modifiers])], down_with = down.length ? ` with ${down.join("+")}` : "";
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
        let rule = (full ? DESTRUCTIVE : TARGETS).test(target) ? "This may be hard to undo." : undefined;
        // The middle button pastes the text that was selected last.
        if (button === "middle" && TERMINAL.test(target)) rule = pasted("The middle button pastes text there that nobody has checked.");
        else if (!full && down.includes("alt")) rule ??= "With alt, a click can download something.";
        const unclear = full ? (!target || VAGUE.test(target)) && flagged || undefined : unnamed ?? flagged;
        return {
          label: `${verb}${down_with} on ${place} at ${x},${y}`, at: [x, y], ask: rule ?? unclear,
          run: [["input.pointer", { action: "click", x, y, button, count, ...(modifiers.length ? { modifiers } : {}) }]],
        };
      }
      case "drag": {
        const { x, y, to_x, to_y } = a;
        return {
          label: `Drag${down_with} ${place} at ${x},${y} to ${a.to_target ? short(String(a.to_target), 60) : "an unnamed spot"} at ${to_x},${to_y}`,
          at: [x, y], to: [to_x, to_y], ask: dropped(a.target, a.to_target, flagged),
          run: [["input.pointer", { action: "drag", x, y, to_x, to_y, ...(modifiers.length ? { modifiers } : {}) }]],
        };
      }
      case "hold": {
        const [, button] = String(a.keys).trim().match(/^mouse (left|right|middle)$/i) ?? [];
        if (!button) {
          const keys = split(String(a.keys));
          holding.push(...keys.filter((key) => !holding.includes(key)));
          return { label: `Hold ${a.keys}`, ask: full ? undefined : flagged, run: [["input.key", { keys: a.keys, action: "hold" }]], waits: true };
        }
        if (button_held) return { label: name, error: `The ${button_held} is held already.` };
        if (!Number.isFinite(a.x) || !Number.isFinite(a.y)) return { label: name, error: "A mouse button also needs x and y inside the screenshot." };
        const [x, y] = [Math.round(a.x), Math.round(a.y)];
        holding.push(`${button.toLowerCase()} button`);
        return {
          label: `Hold the ${button.toLowerCase()} mouse button${down_with} on ${place} at ${x},${y}`, at: [x, y], waits: true,
          // Where it goes from there is not known yet, and later it is too late for a question.
          ask: full ? dropped(a.target, a.target, flagged) : "The mouse button stays down, so this can become a drag to anywhere.",
          run: [["input.pointer", { action: "hold", x, y, button: button.toLowerCase() }]],
        };
      }
      case "release": {
        const run: Step["run"] = [["input.release", {}]], label = holding.length ? `Release ${holding.join(", ")}` : "Release everything";
        holding = [];
        const is_somewhere = a.x !== undefined || a.y !== undefined;
        if (!button_held || !is_somewhere) return { label, run };
        if (!Number.isFinite(a.x) || !Number.isFinite(a.y)) return { label: name, error: "x and y must both be numbers inside the screenshot. Say where on it this is." };
        const [x, y] = [Math.round(a.x), Math.round(a.y)];
        run.unshift(["input.pointer", { action: "release", button: button_held.split(" ")[0], at: [x, y] }]);
        return { label: `${label} on ${place} at ${x},${y}`, to: [x, y], ask: dropped(undefined, a.target, flagged, false), run };
      }
      case "scroll": {
        const { x, y, direction, amount } = a;
        if (!WHEEL[direction]) return { label: name, error: "direction must be up, down, left or right." };
        const [dx, dy] = WHEEL[direction];
        return { label: `Scroll ${direction} ${amount}x`, run: [["input.pointer", { action: "scroll", x, y, dx: dx * amount, dy: dy * amount }]] };
      }
      case "key": {
        // With a held ctrl, a plain q closes the program too.
        const keys = [...split(String(a.keys)), ...holding];
        const has = (...names: string[]) => names.some((key) => keys.includes(key));
        const enter = has("enter", "return", "kp_enter", "iso_enter", "linefeed"), ctrl = has("ctrl"), alt = has("alt");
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
        return { label: `Press ${a.keys}${holding.length ? ` while holding ${holding.join("+")}` : ""}`, ask: rule ?? (full ? undefined : flagged), run: [["input.key", { keys: a.keys }]], done };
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

    /** Text that nobody has seen may now be in the terminal, so an Enter after it asks as well. */
    function pasted(why: string): string {
      typed.push({ text: "text that was dropped or pasted there" });
      return why;
    }

    /** Why it asks before something is dropped. Both ends count: a file onto the trash, or the trash onto a file. */
    function dropped(what: unknown, where: unknown, flagged: string | undefined, is_whole = true): string | undefined {
      const names = [what, where].map((name) => String(name ?? "")), [, to] = names;
      if (TERMINAL.test(to)) return pasted("What is dropped into a terminal is not checked like typed text.");
      if (names.some((name) => (full ? DESTRUCTIVE : TARGETS).test(name))) return "This may be hard to undo.";
      if (!full && PLACES.test(to)) return "This may move or copy files.";
      if (!to || is_whole && !names[0]) return full ? flagged : "The model does not say what is dragged where.";
      return full ? undefined : flagged;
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
