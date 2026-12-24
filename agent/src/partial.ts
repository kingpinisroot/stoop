// Findet in JSON, das noch ankommt, die Elemente einer Liste, die schon vollständig sind.

/** Für `{"…": …, "<key>": [{…}, {…}]}`. Alles andere übergeht es. Ob das Ganze gültig ist, prüft es nicht. */
export class Items {
  #key: string;
  #text = "";
  #read = 0;
  #depth = 0;
  /** Beginn des Strings, in dem wir gerade stecken. */
  #string = -1;
  /** Letzter String auf der obersten Ebene, in der Liste der Name davor. */
  #name = "";
  #listed = false;
  #start = -1;

  constructor(key: string) {
    this.#key = key;
  }

  /** Nimmt das nächste Stück und liefert, was dadurch fertig wurde. */
  push(piece: string): unknown[] {
    const found: unknown[] = [];
    this.#text += piece;
    for (; this.#read < this.#text.length; this.#read++) {
      const at = this.#read, letter = this.#text[at];
      if (this.#string >= 0) {
        if (letter === "\\") {
          if (at + 1 === this.#text.length) break; // Was maskiert ist, kommt erst mit dem nächsten Stück.
          this.#read++;
        } else if (letter === '"') {
          if (this.#depth === 1) this.#name = this.#text.slice(this.#string + 1, at);
          this.#string = -1;
        }
      } else if (letter === '"') {
        this.#string = at;
      } else if (letter === "{" || letter === "[") {
        this.#depth++;
        if (this.#depth === 2) this.#listed = letter === "[" && this.#name === this.#key;
        if (this.#depth === 3 && this.#listed) this.#start = at;
      } else if (letter === "}" || letter === "]") {
        if (this.#depth === 3 && this.#listed) {
          try {
            found.push(JSON.parse(this.#text.slice(this.#start, at + 1)));
          } catch {
            this.#listed = false; // Ab hier stimmt etwas nicht. Das Ende der Antwort klärt es.
          }
        }
        this.#depth--;
      }
    }
    return found;
  }
}
