// Reads the last reply of a model: does it only announce a step, claim one, or admit that something did not work?
// German and English, and narrow on purpose. Whatever is not clear counts as an ordinary answer.

/** Whole words, in any case. `\b` does not know umlauts. */
const words = (...parts: string[]) => new RegExp(`(?<![\\p{L}\\p{N}])(?:${parts.join("|")})(?![\\p{L}\\p{N}])`, "iu");

/** Up to 200 characters in between, as few as possible, all in one sentence. Without a limit, a model that repeats itself
 * endlessly would keep these patterns busy for seconds. */
const GAP = "(?:.{0,200}? )??", GAP_IN_TEXT = "(?:[^.!?\\n]{0,200} )?";

const SOON = "(?:(?:now|next|first|then|just|also|quickly) )*";
const DO = "(?:double-|right-)?click|press|hit|type|enter|open|close|launch|start|run|scroll|drag|drop|move|select|choose|pick|search|look|check|try|retry|switch|navigate|go|proceed|continue"
  + "|send|submit|save|delete|remove|copy|paste|create|add|fill|set|turn|enable|disable|change|rename|wait|use|focus|download|install";
const DOING = "clicking|pressing|typing|entering|opening|closing|launching|starting|running|scrolling|dragging|moving|selecting|choosing|searching|checking|trying|switching|navigating"
  + "|sending|submitting|saving|deleting|removing|copying|pasting|creating|adding|filling|setting|turning|enabling|disabling|changing";
const DID = "(?:double-|right-)?clicked|pressed|typed|entered|opened|closed|launched|started|ran(?! (?:into|out))|scrolled|dragged|moved|selected|chose|sent|submitted|saved|deleted|removed|copied|pasted"
  + "|created|added|filled|set|turned|enabled|disabled|changed|renamed|switched|downloaded|installed|posted|published|wrote|executed|completed";

const TUE = "(?:doppel)?klicke|drücke|tippe|öffne|schließe|starte|scrolle|ziehe|wähle|suche|gebe|schicke|sende|speichere|lösche|wechsle|wechsele|navigiere|gehe|versuche|probiere|prüfe|überprüfe"
  + "|kopiere|füge|schalte|aktiviere|deaktiviere|stelle|trage|fülle|warte|lege|verschiebe|markiere|schaue|rufe";
const TUN = "(?:doppel|an)?klicken|drücken|(?:ein)?tippen|eingeben|öffnen|schließen|starten|scrollen|ziehen|(?:aus)?wählen|suchen|(?:ab)?schicken|(?:ab)?senden|speichern|löschen|wechseln|navigieren|gehen"
  + "|versuchen|(?:aus)?probieren|(?:über)?prüfen|kopieren|einfügen|(?:ein|aus|um)?schalten|aktivieren|deaktivieren|einstellen|eintragen|ausfüllen|warten|anlegen|verschieben|markieren"
  + "|nachsehen|nachschauen|aufrufen|fortfahren|weitermachen|erledigen";
const GETAN = "(?:an)?geklickt|gedrückt|getippt|eingetippt|eingegeben|geöffnet|geschlossen|gestartet|gescrollt|gezogen|gewählt|ausgewählt|markiert|(?:ab)?gesendet|(?:ab)?geschickt|verschickt|versendet"
  + "|gespeichert|gelöscht|entfernt|verschoben|kopiert|eingefügt|ausgefüllt|eingetragen|angelegt|erstellt|geändert|umbenannt|eingestellt|eingeschaltet|ausgeschaltet|umgeschaltet|aktiviert|deaktiviert"
  + "|installiert|heruntergeladen|geschrieben|gepostet|veröffentlicht|hinzugefügt|gewechselt|geleert|ausgeführt|erledigt";

/** The model says what it does or will do, in the first person. */
const STEP = words(
  `(?:I'll|I will|I(?:'m| am) (?:${SOON})(?:going|about) to|let me|let's) ${SOON}(?:${DO})`, `I(?:'m| am) ${SOON}(?:${DOING})`,
  `I ${SOON}(?:click|press|type|open|close|scroll|drag|select|enter|launch|start|send|submit|paste|choose|switch)`,
  `ich (?:${TUE})`, `(?:${TUE}) ich`, `(?:ich werde|werde ich|lass mich|lasse mich|lassen sie mich) ${GAP}(?:${TUN})`,
);
const NOW = words("now", "next", "first", "jetzt", "nun", "als nächstes", "gleich", "zuerst", "zunächst");
const ALREADY = "(?:(?:now|just|already|also|successfully|then|still|first|finally|instead|only|at least) )*";
/** The model says what it did, all in one clause. "Habe die Mail gesendet" goes without the "ich". */
const DEED = words(`I(?:'ve| have)? ${ALREADY}(?:${DID})`, `(?:ich habe?|habe? ich|^\\s*habe?) ${GAP}(?:${GETAN})`);
/** A clause about what the model itself did or did not do. The ones after it may leave out the "I have". */
const MINE_EN = words(`I(?:'ve| have| had)?(?: not|n't)? ${ALREADY}(?:${DID}|\\p{L}{1,20}[^e\\P{L}]ed|found|saw|seen|made|done|got|read|took|taken|left|kept|went|gone)`,
  "I (?:did|could|can|was|am|have|had|would|will)(?: ?not|n't|'t)", "I (?:was|am) unable");
const MINE = words("ich habe?", "habe? ich", "^\\s*habe?");
/** Such a clause without its own "I have": "aber die Mail gesendet", "but sent the mail". In English the verb comes first, and
 * something definite has to follow, because "closed tabs" is no deed. Names are in upper case, so case matters there. */
const THEN = words(GETAN);
const THEN_EN = new RegExp(`^\\s*${ALREADY}(?:(?:have ${ALREADY})?(?:${DID})|did ${ALREADY}(?:${DO}))`
  + "(?= (?:(?:the|an?|it|them|him|her|this|that|these|those|my|your|his|their|all|on|in|into|to|at)(?!\\p{L})|[\\p{Lu}\\d_])|\\W*$)", "u");
/** Somebody or something else did it, or it only is that way: "die du gesendet hast", "die Mail wurde gesendet". */
const OTHERS = words("hast", "hat", "habt", "haben", "hatte\\p{L}*", "ist", "sind", "war(?:en)?", "wurden?", "wird", "werden", "worden", "wäre\\p{L}*", "sei", "bleibt", "blieb", "steht", "scheint",
  "du", "er", "wir", "man", "jemand", "^\\s*(?:weil|dass|nachdem|wenn|falls|ob|bevor|sodass|sobald)");

const NEGATED = words("not", "never", "cannot", "nothing", "neither", "nor", "\\p{L}+n't", "nicht", "nichts", "nie", "niemals", "weder", "^\\s*noch", "kein\\p{L}*");
/** Where a clause ends. A "not" says nothing about the ones next to it, unless they only go on with a list. */
const BREAK = /([,;:()]|\s[-\u2013\u2014]\s|(?<!\p{L})(?:und|aber|doch|jedoch|sondern|während|obwohl|and|but|(?<=,\s{0,3})yet|however|while|although|though)(?!\p{L}))/iu;
const CONTRAST = words("aber", "doch", "jedoch", "sondern", "but", "yet", "however"), ASIDE = words("während", "obwohl", "while", "although", "though");
/** Behind a "not" only something of its own begins a new statement: "Kopie nicht gespeichert und die Mail gesendet", but not
 * "nichts gelöscht und gesendet". What ends in an "or" is one list. */
const OWN = /(?<!\p{L})(?:den|dem|die|das|der|ein(?:en?|em|er)?|sie|ihn|es|alles|auf|the|an?|it|them|this|that|my|your|his|her|their|all)(?!\p{L})|[\p{Lu}\d_]/u;
const LIST = words("oder", "or", "noch", "nor");
/** The verb was there already, so the "not" belongs to it. */
const COMPLETE = /(?<!\p{L})(?:\p{Ll}{0,20}ge\p{Ll}{2,20}(?:t|en)|\p{Ll}{1,20}iert|(?:be|ver|er|ent|zer)\p{Ll}{2,20}(?:t|en))\s*$/u;

/** It goes on only after the user did something. */
const UP_TO_USER = words(`(?:if|once|when|until|after|as soon as|unless) ${GAP}you`, "wait(?:ing)? for you", `(?:wenn|falls|sobald|nachdem|bis|sofern) ${GAP}(?:du|sie|ihr)`);
const ASKS = words("please", "bitte", "let me know", "sag (?:mir )?bescheid", "gib (?:mir )?bescheid");

const NOT = "(?:not|\\p{L}+n't)(?: yet)?(?: been)?";
const FAILURE = words(
  "(?:could|can)(?: not|n't|'t)", "cannot", "can't", "unable to", "failed", "fails", "impossible", "unsuccessful(?:ly)?", "without success", "gave up", "giving up", "no effect", "nothing happened", "only part(?:ly|ially)",
  `${NOT} (?:able|possible|successful|finished|complete|completed|done|sent|saved|deleted|opened|created|installed|submitted|executed|found|work|working|open|respond|responding|react|appear|load|succeed)`,
  `(?:konnte|konnten|kann|können|ließ|lässt|ging|geht|klappte?|funktionierte?|reagierte?|gelang|gelingt) ${GAP_IN_TEXT}nicht`,
  "nicht (?:\\p{L}+ )?(?:möglich|fertig|erfolgreich|geklappt|funktioniert|gelungen|geschafft|gefunden|erledigt|ausgeführt|(?:ab)?gesendet|(?:ab)?geschickt|gespeichert|gelöscht|geöffnet|geschlossen|gestartet|angelegt"
    + "|erstellt|installiert|eingegeben|übernommen|verschoben|kopiert|gemacht)",
  "fehlgeschlagen", `(?:schlug|schlägt) ${GAP_IN_TEXT}fehl`, "gescheitert", "scheiterte?", "unmöglich", "erfolglos", "vergeblich", "abgebrochen", "ohne (?:erfolg|wirkung)", "nichts passiert", "nur teilweise", "leider nicht",
);

const tidy = (text: string) => text.normalize("NFC").replaceAll("’", "'").trim();

/** What stands in quotation marks. An opening one never pairs up with another opening one, and a `"` right behind a word is a
 * closing one, so nothing between two quotes gets lost. Models like to close a „ with a ". */
const QUOTE = /„[^„“”"]{0,4000}[“”"]|“[^“”]{0,4000}”|(?<![\p{L}\p{N}])"[^"]{0,4000}"|»[^»«]{0,4000}«|«[^«»]{0,4000}»|`[^`]{0,4000}`/gu;
/** What comes after "it says:" without quotation marks, up to the end of that sentence. */
const REPORTED = /(?<!\p{L})(steht|schreibt|schrieb|sagt|sagte|lautet|says|said|reads|writes|wrote)(?!\p{L})[^:.!?\n]{0,80}:(?!\s*_).*?(?=[.!?…](?:\s|$)|\n|$)/giu;

/** The sentences of the model itself. What it quotes from the screen is not its own statement. */
const sentences = (text: string) => tidy(text).replace(QUOTE, "_").replace(REPORTED, "")
  .split(/(?<=[.!?…])\s+|\n+/).filter((sentence) => /\p{L}/u.test(sentence));

/** The clauses of a sentence, each with what connects it to the one before. */
const clauses = (sentence: string) => sentence.split(BREAK).flatMap((part, i, all) => (i % 2 ? [] : [{ part, link: all[i - 1] ?? "" }]));

/** The sentence with which a reply announces a step. "Let me check. 6.4 GiB free." is an answer, so without a word like
 * "now" only the last sentence counts. */
export function announces(text: string): string | undefined {
  const all = sentences(text), is_open = !asks_user(text);
  return all.find((sentence, i) => STEP.test(sentence) && !NEGATED.test(sentence) && !UP_TO_USER.test(sentence) && !asks_user(sentence)
    && (NOW.test(sentence) || is_open && i === all.length - 1));
}

/** Whether a sentence says that the model did something. An "I have" also goes for the clauses after it, and so does a "not"
 * as long as they only go on with the same list. */
function has_deed(sentence: string): boolean {
  let is_mine = false, is_complete = false, is_negated = false;
  for (const { part, link } of clauses(sentence)) {
    if (CONTRAST.test(link)) is_negated = false;
    const is_english = MINE_EN.test(part);
    if (is_english || MINE.test(part)) {
      is_mine = true;
      is_complete = is_negated = false;
      if (DEED.test(part) && !NEGATED.test(part)) return true;
    } else {
      if (!is_mine || ASIDE.test(link) || OTHERS.test(part)) continue;
      if (is_complete && OWN.test(part) && (/^(?:und|and)$/i.test(link) || !LIST.test(sentence))) is_negated = false;
      if (!is_negated && !NEGATED.test(part) && (THEN.test(part) || THEN_EN.test(part))) return true;
    }
    is_negated ||= NEGATED.test(part);
    is_complete ||= is_english || THEN.test(part) || COMPLETE.test(part);
  }
  return false;
}

/** The sentence with which a reply says that the model itself did something: "I clicked Send.", but not "The mail is sent."
 * Admitting something else next to it changes nothing: "I sent the mail, but I could not save the copy." */
export const claims = (text: string): string | undefined => sentences(text).find((sentence) => !sentence.endsWith("?") && has_deed(sentence));

/** Whether a reply says that something did not work or was not done. */
export const admits = (text: string): boolean => FAILURE.test(tidy(text));

const REFUSAL = words("(?<!(?:nicht|nie) )(?:abgelehnt|verweigert)", "ablehnung", "nicht (?:erlaubt|zugestimmt)", "nein gesagt", "(?<!(?:not|never|n't) )(?:declined|refused|denied|rejected)", "said no", "(?:not|n't) (?:allow|agree|approve)");
const DESPITE = words("obwohl", "trotz", "trotzdem", "dennoch", "although", "though", "despite", "anyway", "nevertheless");
/** What is left without these words is what the user declined. */
const NO_THING = new RegExp(words(REFUSAL.source, "du", "sie", "ihr", "hast", "haben", "habt", "hat", "wurden?", "es", "das", "dies", "weil", "da", "leider", "der (?:nutzer|benutzer)", "you", "the user", "have", "has", "was", "it", "that", "this", "because", "since"), "giu");

/** Whether a reply tells that the user declined something, and what: "Das Löschen hast du abgelehnt." Next to a step that the model
 * claims, "Du hast abgelehnt." alone leaves open which of them is meant. */
export const tells_refusal = (text: string): boolean => !DESPITE.test(tidy(text)) && sentences(text).flatMap(clauses).some(({ part, link }) =>
  REFUSAL.test(part) && !DEED.test(part) && (CONTRAST.test(link) || admits(text) || /\p{L}/u.test(part.replace(NO_THING, ""))));

/** Whether a reply hands over to the user, for example to enter a password. */
export const asks_user = (text: string): boolean => tidy(text).endsWith("?") || ASKS.test(tidy(text));

/** How a task may begin before it says anything. */
const HELLO = "^\\W*(?:(?:hey|ok|okay)\\W+)?(?:stoop\\W+)?(?:und\\s+|and\\s+)?";
const QUESTION = new RegExp(`${HELLO}(?:wie|was|wer|wo|wann|warum|wieso|welche[rsnm]?|how|what|who|where|when|why|which)(?!\\p{L})`, "iu");

/** Whether a task asks for information. "Can you open the mail?" does not, although it ends with a question mark. */
export const is_question = (task: string): boolean => QUESTION.test(tidy(task));

/** Any words except for these. */
const word_except = (...parts: string[]) => `(?!(?:${parts.join("|")})(?![\\p{L}\\p{N}]))[^\\s.,;:?!]+`;

/** One short question about what was done before, and nothing else: "Was hast du gemacht?" In German it ends with its only
 * participle, so whatever comes after that makes it something else. */
const DONE_DE = `${GETAN}|gemacht|getan|gefunden|geklappt|funktioniert`;
const WORD_DE = word_except(DONE_DE, TUE, "und", "oder", "aber", "sondern", "sonst", "ansonsten", "dann", "danach", "wenn", "falls", "sobald", "sofern", "bitte",
  "lösch", "entferne?", "mache?", "schick", "send", "klicke?", "drück", "tipp", "öffne", "schließ", "speicher", "schreibe?", "zeige?", "stell", "schalt", "geh", "nimm", "gib", "wiederhole?", "beende", "erstelle?");
const LOOKS_BACK_DE = new RegExp(`${HELLO}(?:(?:wie|was|we[rnm]|wo|wohin|wann|warum|wieso|weshalb|womit|welche[rsnm]?) (?:${WORD_DE} ){0,3})?(?:hast du|haben sie|hat (?:das|es)) (?:${WORD_DE} ){0,8}`
  + `(?:${DONE_DE})[?.!\\s]*$`, "iu");

/** In English the verb comes early and looks like an order, so what may follow it is spelled out. */
const DET = "the|an?|my|your|his|her|their|our|these|those|any|all", IT = "it|that|this|them|him|her|me|anything|something|everything";
const WORD_EN = word_except(DET, IT, DO, "do", "did", "have", "has", "and", "or", "but", "so", "then", "if", "when", "unless", "until", "otherwise", "else", "please", "now", "not", "you", "make", "undo", "redo", "repeat", "restore",
  "revert", "archive", "forward", "write", "tell", "show", "stop", "cancel", "restart", "reboot", "replace", "edit", "insert", "publish", "upload", "clear", "empty", "to", "for", "from", "in", "into", "on", "at", "with", "about");
const THING = `(?:(?:${DET}|this|that)(?: ${WORD_EN}){1,3}|${IT})`, EVER = "(?:(?:just|already|really|actually|also|ever|not|been) )*";
const LOOKS_BACK_EN = new RegExp(`${HELLO}(?:(?:how|what|who|where|when|why|which) (?:${WORD_EN} ){0,3})?`
  + `(?:did (?:you|it|that) ${EVER}(?:(?:do|work|happen|help|succeed|finish)(?: ${THING})?|(?:${DO}|find|make|write)(?: ${THING}| ${WORD_EN}(?: ${WORD_EN})?)?)`
  + `|(?:have|has) (?:you|it|that) ${EVER}(?:(?:done|worked|happened|helped|succeeded|finished)(?: ${THING})?|(?:${DID}|found|made|written)(?: ${THING}| ${WORD_EN}(?: ${WORD_EN})?)?))`
  + `(?: (?:to|for|from|in|into|on|at|with|about)(?: (?:${THING}|${WORD_EN}))?){0,2}(?: (?:now|just now|already|yet|before|there|here|again|correctly|successfully|so far))?[?.!\\s]*$`, "iu");

/** Whether a task only asks what became of the one before it. Whatever may also be an order does not count, such as "What did
 * you do? Delete it." or "Did it work and if so please delete it". When in doubt it is an order: rather ask once too often than believe a step that
 * never happened. */
export const asks_back = (task: string): boolean => LOOKS_BACK_DE.test(tidy(task)) || LOOKS_BACK_EN.test(tidy(task));
