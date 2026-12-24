// Finds in JSON that is still arriving the items of a list that are already complete.

/** For `{"…": …, "<key>": [{…}, {…}]}`. It ignores everything else. It does not check whether the whole
 * thing is valid. */
export class Items {
  #key: string;
  #text = "";
  #read = 0;
  #depth = 0;
  /** Start of the string we are currently in. */
  #string = -1;
  /** Last string on the top level; for the list, the name before it. */
  #name = "";
  #listed = false;
  #start = -1;

  constructor(key: string) {
    this.#key = key;
  }

  /** Takes the next piece and returns what became complete through it. */
  push(piece: string): unknown[] {
    const found: unknown[] = [];
    this.#text += piece;
    for (; this.#read < this.#text.length; this.#read++) {
      const at = this.#read, letter = this.#text[at];
      if (this.#string >= 0) {
        if (letter === "\\") {
          if (at + 1 === this.#text.length) break; // What is escaped only arrives with the next piece.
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
            this.#listed = false; // Something is wrong from here on. The end of the reply clears it up.
          }
        }
        this.#depth--;
      }
    }
    return found;
  }
}
