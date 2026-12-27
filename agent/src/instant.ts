// Commands that need no model: "scroll down", "neuer Tab", "press ctrl+l". The whole text has to be such a command.
// Anything else, anything longer and anything unclear is a task for the model.
// What comes out here are ordinary actions. They go through the same rules, approvals and guard as those of a model.

/** Actions as the model would send them. A `scroll` has no place yet, it goes to the middle of the screen. */
export type Action = { action: "scroll"; direction: "up" | "down" | "left" | "right"; amount: number } | { action: "key"; keys: string };
/** `said` is the result for the user, in the language of the command. */
export type Instant = { action: Action; said: string };

type Entry = [action: Action, german: string, english: string, commands: { de: string[]; en: string[] }];

const HALF_PAGE = 5, PAGE = 10, BIT = 2;
const scroll = (direction: "up" | "down" | "left" | "right", amount = HALF_PAGE): Action => ({ action: "scroll", direction, amount });
const key = (keys: string): Action => ({ action: "key", keys });

/** For "scroll …", with every form of the direction. */
const WAYS: [direction: "up" | "down" | "left" | "right", german: string, english: string, words: { de: string[]; en: string[] }][] = [
  ["down", "Nach unten gescrollt.", "Scrolled down.", { de: ["runter", "nach unten", "herunter", "tiefer", "weiter runter", "weiter nach unten"], en: ["down", "further down"] }],
  ["up", "Nach oben gescrollt.", "Scrolled up.", { de: ["hoch", "nach oben", "rauf", "höher", "weiter hoch", "weiter nach oben"], en: ["up", "further up"] }],
  ["left", "Nach links gescrollt.", "Scrolled left.", { de: ["links", "nach links"], en: ["left", "to the left"] }],
  ["right", "Nach rechts gescrollt.", "Scrolled right.", { de: ["rechts", "nach rechts"], en: ["right", "to the right"] }],
];

const COMMANDS: Entry[] = [
  [scroll("down"), "Nach unten gescrollt.", "Scrolled down.", { de: ["runter", "weiter runter"], en: [] }],
  [scroll("up"), "Nach oben gescrollt.", "Scrolled up.", { de: ["hoch", "weiter hoch"], en: [] }],
  [scroll("down", PAGE), "Eine Seite nach unten.", "One page down.", { de: ["seite runter", "seite nach unten", "eine seite runter", "eine seite nach unten"], en: ["page down", "one page down"] }],
  [scroll("up", PAGE), "Eine Seite nach oben.", "One page up.", { de: ["seite hoch", "seite nach oben", "eine seite hoch", "eine seite nach oben"], en: ["page up", "one page up"] }],
  // Ctrl+Tab goes through the last used tabs in some browsers, this one always through their order.
  [key("ctrl+PageDown"), "Nächster Tab.", "Next tab.", { de: ["nächster tab", "nächsten tab", "zum nächsten tab"], en: ["next tab", "go to the next tab"] }],
  [key("ctrl+PageUp"), "Vorheriger Tab.", "Previous tab.", { de: ["vorheriger tab", "vorherigen tab", "voriger tab", "zum vorherigen tab"], en: ["previous tab", "go to the previous tab"] }],
  [key("ctrl+t"), "Neuer Tab.", "New tab.", { de: ["neuer tab", "neuen tab", "neuen tab öffnen", "öffne einen neuen tab"], en: ["new tab", "open a new tab"] }],
  // In a terminal Ctrl+R would search the history.
  [key("F5"), "Neu geladen.", "Reloaded.", { de: ["neu laden", "seite neu laden", "lade neu", "lade die seite neu", "aktualisieren"], en: ["reload", "refresh", "reload the page", "refresh the page"] }],
  [key("alt+Left"), "Zurück.", "Went back.", { de: ["zurück", "geh zurück", "gehe zurück", "seite zurück"], en: ["back", "go back"] }],
  [key("alt+Right"), "Vorwärts.", "Went forward.", { de: ["vorwärts", "geh vorwärts", "gehe vorwärts", "seite vor"], en: ["forward", "go forward"] }],
  [key("ctrl+f"), "Suche geöffnet.", "Opened the search.", { de: ["suchen", "suche öffnen"], en: ["find", "open search"] }],
  [key("ctrl+z"), "Rückgängig gemacht.", "Undone.", { de: ["rückgängig", "rückgängig machen", "mach das rückgängig"], en: ["undo", "undo that"] }],
  [key("ctrl+shift+z"), "Wiederholt.", "Redone.", { de: ["wiederholen", "wiederherstellen"], en: ["redo", "redo that"] }],
  [key("ctrl+plus"), "Vergrößert.", "Zoomed in.", { de: ["zoom rein", "rein zoomen", "reinzoomen", "zoome rein"], en: ["zoom in"] }],
  [key("ctrl+minus"), "Verkleinert.", "Zoomed out.", { de: ["zoom raus", "raus zoomen", "rauszoomen", "zoome raus"], en: ["zoom out"] }],
  [key("ctrl+0"), "Zoom zurückgesetzt.", "Zoom reset.", { de: ["zoom zurücksetzen"], en: ["zoom reset", "reset zoom", "reset the zoom"] }],
  // Ctrl+C would end the program that runs in a terminal. This copies there too.
  [key("ctrl+Insert"), "Kopiert.", "Copied.", { de: ["kopieren", "kopiere das", "kopier das"], en: ["copy", "copy that"] }],
  [key("ctrl+v"), "Eingefügt.", "Pasted.", { de: ["einfügen"], en: ["paste", "paste it"] }],
  [key("ctrl+a"), "Alles ausgewählt.", "Selected everything.", { de: ["alles auswählen", "alles markieren", "markiere alles", "wähle alles aus"], en: ["select all", "select everything"] }],
  [key("Escape"), "Escape gedrückt.", "Pressed Escape.", { de: [], en: ["escape", "esc"] }],
  [key("Enter"), "Enter gedrückt.", "Pressed Enter.", { de: ["eingabetaste"], en: ["enter"] }],
  [key("space"), "Leertaste gedrückt.", "Pressed Space.", { de: ["leertaste"], en: ["space"] }],
];

const TABLE = new Map<string, Instant>();
const add = (command: string, action: Action, said: string) => TABLE.set(command, { action, said });
for (const [action, german, english, { de, en }] of COMMANDS) {
  for (const command of de) add(command, action, german);
  for (const command of en) add(command, action, english);
}
for (const [direction, german, english, { de, en }] of WAYS) {
  for (const way of de) {
    for (const verb of ["scroll", "scrolle", "scrollen"]) {
      add(`${verb} ${way}`, scroll(direction), german);
      for (const bit of ["etwas", "ein bisschen", "ein wenig", "ein stück"]) add(`${verb} ${bit} ${way}`, scroll(direction, BIT), german);
    }
    add(`${way} scrollen`, scroll(direction), german);
  }
  for (const way of en) {
    add(`scroll ${way}`, scroll(direction), english);
    for (const bit of ["a bit", "a little", "a little bit"]) {
      add(`scroll ${way} ${bit}`, scroll(direction, BIT), english);
      add(`scroll ${bit} ${way}`, scroll(direction, BIT), english);
    }
  }
}

const MODIFIERS: Record<string, string> = {
  ctrl: "ctrl", control: "ctrl", strg: "ctrl", steuerung: "ctrl", alt: "alt", shift: "shift", umschalt: "shift", umschalttaste: "shift", super: "super", windows: "super",
};
/** Keys as they are said, and as stoopd knows them. */
const KEYS: Record<string, string> = {
  enter: "Enter", return: "Enter", eingabe: "Enter", eingabetaste: "Enter", escape: "Escape", esc: "Escape", tab: "Tab", tabulator: "Tab",
  space: "space", leertaste: "space", leerzeichen: "space", backspace: "BackSpace", rücktaste: "BackSpace", delete: "Delete", entf: "Delete", entfernen: "Delete",
  home: "Home", pos1: "Home", end: "End", ende: "End", insert: "Insert", einfg: "Insert",
  "page up": "PageUp", pageup: "PageUp", "bild hoch": "PageUp", "bild auf": "PageUp", "page down": "PageDown", pagedown: "PageDown", "bild runter": "PageDown", "bild ab": "PageDown",
  up: "Up", "arrow up": "Up", "up arrow": "Up", "pfeil hoch": "Up", "pfeil nach oben": "Up", down: "Down", "arrow down": "Down", "down arrow": "Down", "pfeil runter": "Down", "pfeil nach unten": "Down",
  left: "Left", "arrow left": "Left", "left arrow": "Left", "pfeil links": "Left", "pfeil nach links": "Left", right: "Right", "arrow right": "Right", "right arrow": "Right", "pfeil rechts": "Right", "pfeil nach rechts": "Right",
  plus: "plus", minus: "minus", ...Object.fromEntries(Array.from({ length: 12 }, (_, i) => [`f${i + 1}`, `F${i + 1}`])),
};

/** They leave the desktop session or lock it, so the model and the user should think twice. */
const LEAVES = /^(ctrl\+alt\+.*|super\+l)$/;

/** Which commands run at once, without the model. "scroll" is for a terminal: it has the focus, so keys would end up
 * there. */
export type Scope = "all" | "scroll";

/** The command that a task consists of, if it may run at once. Such a task needs no provider, no key and no consent. */
export function at_once(task: string, scope: Scope = "all"): Instant | null {
  const command = instant(task);
  return command && (scope === "all" || command.action.action === "scroll") ? command : null;
}

/** Returns `null` if the text is anything but exactly one such command. */
export function instant(task: string): Instant | null {
  const text = task.normalize("NFC").toLowerCase().replace(/\s+/g, " ").trim()
    // How it is addressed, politeness and the full stop of a dictation change nothing.
    .replace(/^(hey |ok |okay )?stoop[,:.!]? /, "").replace(/^(bitte|please),? /, "").replace(/,? (bitte|please)[.!]?$/, "").replace(/ ?[.!]$/, "");
  return TABLE.get(text) ?? pressed(text);
}

/** "press ctrl+l", "drücke die Taste F5" or only "Strg+F". */
function pressed(text: string): Instant | null {
  const german = text.match(/^drück(?:e|en)? (?:(?:auf )?(?:die )?(?:taste )?)(.+)$/), english = text.match(/^(?:press|hit) (?:the )?(.+?)(?: key)?$/);
  const named = german?.[1] ?? english?.[1];
  const keys = chord(named ?? text);
  // Without "press" only a shortcut is clear. A letter alone may be the beginning of a longer sentence.
  if (!keys || !named && !keys.includes("+") || /^.$/.test(keys) || LEAVES.test(keys)) return null;
  return { action: key(keys), said: german || !named && /strg|steuerung|umschalt/.test(text) ? `${keys} gedrückt.` : `Pressed ${keys}.` };
}

const modifier = (name: string) => (Object.hasOwn(MODIFIERS, name) ? MODIFIERS[name] : undefined);

function chord(text: string): string | null {
  // "ctrl++" is the plus key.
  const parts = text.replace(/\+ ?\+$/, "+plus").split(/ ?\+ ?| plus (?=.)/).map((part) => part.trim());
  const last = parts.pop()!, modifiers = parts.map(modifier);
  const name = Object.hasOwn(KEYS, last) ? KEYS[last] : /^[a-z0-9]$/.test(last) ? last : !parts.length && modifier(last) === "super" ? "super" : undefined;
  if (!name || modifiers.some((one, i) => !one || modifiers.indexOf(one) !== i)) return null;
  // Always in the same order, so that the rules above recognize it.
  return [...["ctrl", "alt", "shift", "super"].filter((one) => modifiers.includes(one)), name].join("+");
}
