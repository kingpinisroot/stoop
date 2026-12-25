// The hard guard of stoopd, ported line by line from daemon/src/guard.rs so you can try it in the browser.
// Names and order follow the original. If the two ever disagree, guard.rs is right.
(() => {
  "use strict";

  const NO_PRESERVE = "it switches off the protection of the root folder";
  const DELETE = "it would delete the system or a home folder";
  const ACCESS = "it would change permissions of the whole system";
  const DEVICE = "it would write directly to a device";
  const ERASE = "it would format or erase a disk or destroy a file";
  const LOGIN = "it would write to SSH keys or to the sudo rules";
  const BOMB = "it is a fork bomb";
  const LONG = "it is nested too deeply to be checked";

  /** Placeholder for parts that only the shell knows, such as `$(date)`. */
  const UNKNOWN = "\u0001";
  const MEMORY = 64 * 1024;

  const list = (text) => text.trim().split(/\s+/);
  const SYSTEM = list("bin boot dev etc home lib lib32 lib64 libx32 media mnt opt proc root run sbin snap srv sys usr var nix");
  const DEEP = list("boot/efi boot/grub etc/pam.d etc/ssh usr/bin usr/include usr/lib usr/lib64 usr/local usr/sbin usr/share var/lib var/home")
    .map((path) => path.split("/"));
  const KEYWORDS = list("{ } ! if then else elif do while until export declare local readonly typeset alias");
  /** Start another command that appears as an argument. */
  const WRAPPERS = list(`sudo doas pkexec su run0 env nice ionice chrt taskset nohup setsid time timeout watch xargs parallel exec
    command builtin eval busybox toybox stdbuf unbuffer script strace chroot unshare nsenter systemd-run flatpak-spawn distrobox toolbox ssh`);
  const ERASERS = list("mkfs mke2fs mkdosfs mkntfs mkswap newfs wipefs shred blkdiscard lvremove vgremove pvremove srm");
  /** Only dangerous with this subcommand. */
  const ERASERS_WITH = [
    ["cryptsetup", "luksformat"], ["cryptsetup", "lukserase"], ["cryptsetup", "erase"], ["nvme", "format"], ["nvme", "sanitize"],
    ["hdparm", "--security-erase"], ["hdparm", "--trim-sector-ranges"], ["zpool", "destroy"], ["zfs", "destroy"],
  ];
  const DEVICE_WRITERS = list("tee cp mv install ln dd pv truncate sgdisk sfdisk gdisk cfdisk fdisk parted badblocks");
  const DEVICES_WITHOUT_HARM = list("null zero full random urandom stdin stdout stderr tty ptmx pts fd shm tcp udp");
  /** May name files under `~/.ssh` and the sudo rules because they only read. */
  const READERS = list(`ls cat bat less more head tail stat file wc grep diff echo printf test [ du tree realpath readlink sha256sum
    md5sum ssh-add ssh-keygen`);
  /** `find` with only these options hits everything under the folder. */
  const FIND_ALL = list("-delete -exec -execdir -ok -okdir -type -depth -d -mindepth -maxdepth -xdev -mount -print -o -or -f");

  class Blocked extends Error {}
  const block = (why) => { throw new Blocked(why); };

  const is_space = (c) => /^\s$/u.test(c);
  const is_letter = (c) => /^\p{Alphabetic}$/u.test(c);
  const is_alphanumeric = (c) => /^[\p{Alphabetic}\p{N}]$/u.test(c);
  const is_digit = (c) => c >= "0" && c <= "9" && c.length === 1;
  const has_any = (text, letters) => [...letters].some((c) => text.includes(c));

  class Guard {
    constructor(home) {
      this.home = home;
      /** The folder where a terminal probably is. New terminals start in the home folder. */
      this.folder = home;
      /** What was added since the last Enter. Nothing that would be blocked ever stands here. */
      this.line = "";
    }

    copy() {
      return Object.assign(new Guard(this.home), this);
    }

    /** Checks text that is pasted as a whole. Returns the reason if it is blocked, otherwise undefined. */
    text(text) {
      return attempt(() => {
        this.check(text);
        // The cursor can also be at the start of the line.
        if (this.line) this.check(text + this.line);
        this.keep(this.line + text);
      });
    }

    enter() {
      return attempt(() => {
        const shell = new Shell(this);
        shell.run(this.line, 0);
        this.folder = shell.folder;
        const backslashes = this.line.match(/\\*$/)[0].length;
        const quotes = (quote) => (this.line.split(quote).length - 1) % 2 === 1;
        if (backslashes % 2 === 1 || quotes("'") || quotes('"')) this.line += "\n"; // The command continues on the next line.
        else this.line = "";
      });
    }

    keep(line) {
      this.check(line);
      this.line = line.slice(-MEMORY);
    }

    check(text) {
      const plain = text.replace(/\s/gu, "");
      for (let at = plain.indexOf("(){"), n = 0; at >= 0 && n < 100; at = plain.indexOf("(){", at + 3), n++) {
        const name = plain.slice(0, at).match(/[^;|&(){}]*$/)[0];
        if (name && plain.slice(at).includes(`${name}|${name}&`)) block(BOMB);
      }
      new Shell(this).run(text, 0);
    }
  }

  function attempt(work) {
    try {
      work();
    } catch (error) {
      if (error instanceof Blocked) return error.message;
      throw error;
    }
  }

  /** Reads text like a shell and checks every command in it. */
  class Shell {
    constructor({ home, folder }) {
      this.home = home;
      this.folder = folder;
      this.variables = new Map();
      /** Words of the previous command that `xargs` gets through the pipe. */
      this.piped = [];
      /** The previous command ended in a function name such as `shutil.rmtree`. */
      this.removes = false;
    }

    run(text, depth) {
      if (depth > 12) block(LONG);
      const c = [...text];
      let command = new Command();
      const expand = (i) => {
        const [end, found] = this.expand(c, i, depth);
        command.push(found);
        return end;
      };
      for (let i = 0; i < c.length; i++) {
        const x = c[i];
        if (x === "\\") {
          i++;
          if (i < c.length && c[i] !== "\n") command.push(c[i]);
        } else if (x === "'") {
          let end = c.indexOf("'", i + 1);
          if (end < 0) end = c.length;
          command.push(c.slice(i + 1, end).join(""));
          i = end;
        } else if (x === '"') {
          command.push("");
          i++;
          for (; i < c.length && c[i] !== '"'; i++) {
            if (c[i] === "\\" && ["$", "`", '"', "\\"].includes(c[i + 1])) command.push(c[++i]);
            else if (c[i] === "\\" && c[i + 1] === "\n") i++;
            else if (c[i] === "$" || c[i] === "`") i = expand(i);
            else command.push(c[i]);
          }
        } else if (x === "$" || x === "`") {
          command.push("");
          i = expand(i);
        } else if (x === ">") {
          // In `2>file` the 2 is not a word.
          if (command.word !== null && /^[0-9]*$/.test(command.word)) command.word = null;
          command.end_word();
          while ([">", "|", "&"].includes(c[i + 1])) i++;
          command.redirected = true;
        } else if (x === "<") {
          command.end_word();
        } else if (";&|()\n\r".includes(x)) {
          const pipe = x === "|" && c[i + 1] !== "|" && (i === 0 || c[i - 1] !== "|");
          const done = command;
          command = new Command();
          this.command(done, pipe, depth);
        } else if (is_space(x)) {
          command.end_word();
        } else {
          command.push(x);
        }
      }
      this.command(command, false, depth);
    }

    /** Replaces `$NAME`, `${NAME}`, `$'...'`, `$(...)` and backticks. Returns the position of the last character of it. */
    expand(c, start, depth) {
      const until = (from, end) => {
        const at = c.indexOf(end, from);
        return at < 0 ? c.length : at;
      };
      const text = (from, to) => c.slice(Math.min(from, to), to).join("");
      if (c[start] === "`") {
        const end = until(start + 1, "`");
        this.run(text(start + 1, end), depth + 1);
        return [end, UNKNOWN];
      }
      const from = start + 1, x = c[from];
      if (x === "(") {
        let open = 0, end = from;
        for (; end < c.length; end++) {
          open += (c[end] === "(") - (c[end] === ")");
          if (open === 0) break;
        }
        this.run(text(from + 1, end), depth + 1);
        return [end, UNKNOWN];
      }
      if (x === "'") {
        const end = until(from + 1, "'");
        return [end, unescape_ansi(text(from + 1, end))];
      }
      if (x === "{") {
        const end = until(from, "}"), inner = text(from + 1, end);
        let name = "";
        for (const letter of inner) {
          if (!is_alphanumeric(letter) && letter !== "_") break;
          name += letter;
        }
        const rest = inner.slice(name.length).replace(/^:+/, "");
        const fallback = ["-", "=", "+"].includes(rest[0]) ? rest.slice(1) : undefined;
        const value = this.value(name);
        if (value !== undefined && (inner === name || fallback !== undefined)) return [end, value];
        return [end, value === undefined && fallback !== undefined ? fallback : UNKNOWN];
      }
      if (x !== undefined && (is_letter(x) || x === "_")) {
        let end = from;
        while (end < c.length && (is_alphanumeric(c[end]) || c[end] === "_")) end++;
        return [end - 1, this.value(text(from, end)) ?? UNKNOWN];
      }
      if (x !== undefined && (is_digit(x) || "@*#?!-$".includes(x))) return [from, UNKNOWN];
      if (x === '"') return [start, ""];
      return [start, "$"];
    }

    value(name) {
      switch (name.toUpperCase()) {
        case "HOME": return this.home;
        case "IFS": return " ";
        case "PWD": return this.folder;
        case "USER": case "LOGNAME": return this.home.split("/").at(-1);
        default: return this.variables.get(name);
      }
    }

    command(command, pipe, depth) {
      command.end_word();
      let { words } = command;
      const { targets } = command;
      // `sh -c "..."`, `eval "..."`, `ssh host "..."`: an argument can itself be a command.
      for (const word of [...words, ...targets]) {
        if (/[\s;|&()]/u.test(word)) {
          const { folder } = this;
          this.run(word, depth + 1);
          this.folder = folder;
        }
      }
      for (const target of targets) {
        if (this.is_device(target)) block(DEVICE);
        if (this.is_login(target, true)) block(LOGIN);
      }
      while (words.length) {
        const [first] = words, at = first.indexOf("=");
        if (at >= 0 && is_name(first.slice(0, at))) this.variables.set(first.slice(0, at), first.slice(at + 1));
        else if (!KEYWORDS.includes(first)) break;
        words.shift();
      }
      const removed = this.removes;
      this.removes = false;
      if (removed && words.length && this.is_vital(words[0], true)) block(DELETE);
      this.removes = words.length > 0 && ["rmtree", "rmSync", "rm_rf", "remove_dir_all"].some((name) => words.at(-1).endsWith(name));
      const own = [...words];
      if (words.some((word) => ["xargs", "parallel"].includes(base(word)))) words = words.concat(this.piped);
      this.piped = pipe ? own : [];
      if (!words.length) return;
      const [first] = words;

      if (words.some((word) => word.startsWith("--no-pres"))) block(NO_PRESERVE);
      if (words.some((word) => word.startsWith("of=") && this.is_device(word.slice(3)))) block(DEVICE);
      const wrapped = WRAPPERS.includes(base(first)) || base(first) === "find" && words.some((word) => word.startsWith("-exec"));
      // For the same name the first occurrence is enough, since it is also followed by the arguments of all further ones.
      const seen = new Set();
      words.forEach((word, at) => {
        const name = has_any(word, `${UNKNOWN}*?[`) ? "?" : base(word).toLowerCase();
        if (seen.has(name)) return;
        seen.add(name);
        this.program(name, words.slice(at + 1), at === 0 || wrapped);
      });

      // Anything that names the login files and does not just read them counts as writing.
      const program = words.map(base).find((name) => !WRAPPERS.includes(name) && !name.startsWith("-") && !name.includes("=") && !/^[0-9]/.test(name));
      const reads = READERS.includes(program ?? base(first));
      // `ssh -i ~/.ssh/key host` only reads the key.
      const is_key = (at) => at > 0 && ["ssh", "scp", "sftp"].includes(base(first)) && ["-i", "-F"].includes(words[at - 1]);
      if (!reads && words.some((word, at) => !is_key(at) && this.is_login(word, false))) block(LOGIN);
      if (["cd", "pushd"].includes(first)) {
        const folder = words.slice(1).find((word) => !word.startsWith("-") && !word.includes(UNKNOWN));
        this.folder = `/${this.absolute(folder ?? "~").join("/")}`;
      }
    }

    /** `runs`: the word stands where a command stands. The name `?` means: only the shell knows it. */
    program(name, rest, runs) {
      const named = (...names) => rest.some((word) => names.includes(base(word)));
      const recursive = () => rest.some((word) => word.startsWith("--")
        ? word.length > 2 && "recursive".startsWith(word.slice(2))
        : word.startsWith("-") && /[rR]/.test(word));
      const paths = rest.filter((word) => !word.startsWith("-"));
      const vital = (home) => paths.some((path) => this.is_vital(path, home));
      if ((name === "rm" || runs && name === "?") && recursive() && vital(true)) block(DELETE);
      if (["chmod", "chown", "chgrp", "setfacl"].includes(name) && recursive() && vital(false)) block(ACCESS);
      if (name === "mv" && rest.length > 1 && rest.slice(0, -1).some((path) => this.is_vital(path, true))) block(DELETE);
      if (name === "rsync" && rest.some((word) => word.startsWith("--del")) && this.is_vital(rest.at(-1), true)) block(DELETE);
      if (name === "find" && (named("-delete") || named("rm", "shred", "unlink"))) {
        let count = rest.findIndex((word) => /^[-(!]/.test(word));
        const roots = count < 0 ? rest : rest.slice(0, count);
        const all = roots.length ? roots.some((path) => this.is_vital(path, true)) : this.is_vital(".", true);
        count = rest.findIndex((word) => word.startsWith("-exec") || word.startsWith("-ok"));
        const options = (count < 0 ? rest : rest.slice(0, count)).filter((word) => word.startsWith("-"));
        if (all && options.every((word) => FIND_ALL.includes(word))) block(DELETE);
      }
      if (!runs) return;
      const device = ["cp", "mv", "install", "ln"].includes(name)
        ? paths.length > 0 && this.is_device(paths.at(-1))
        : DEVICE_WRITERS.includes(name) && !named("-l", "--list") && paths.some((path) => this.is_device(path));
      if (device) block(DEVICE);
      const has = (part) => rest.some((word) => word.toLowerCase().startsWith(part));
      if (ERASERS.includes(name) || name.startsWith("mkfs.") || ERASERS_WITH.some(([program, part]) => program === name && has(part))) block(ERASE);
      if (name === "ssh-keygen" && !["-l", "-y", "-F"].some((flag) => rest.some((word) => word.startsWith(flag)))) {
        const at = rest.indexOf("-f"), file = at < 0 ? undefined : rest[at + 1];
        if (file === undefined || this.is_login(file, false)) block(LOGIN);
      }
      if (["visudo", "sudoedit", "ssh-copy-id"].includes(name)) block(LOGIN);
    }

    /** Path components without `.`, `..` and double slashes. */
    absolute(path) {
      path = path.replaceAll(UNKNOWN, "").replace(/\*{2,}/g, "*");
      let full = `${this.folder}/${path}`;
      if (path.startsWith("~")) {
        const rest = path.slice(1);
        full = !rest || rest.startsWith("/") ? this.home + rest : `/home/${rest}`;
      } else if (path.startsWith("/")) full = path;
      const parts = [];
      for (const part of full.split("/")) {
        if (part === "..") parts.pop();
        else if (part !== "" && part !== ".") parts.push(part);
      }
      return parts;
    }

    /** Whether without this folder the system or all files of a user would be gone. */
    is_vital(path, home) {
      // `rm -rf "$X"` is an error with an empty variable, `rm -rf "$X/"` then deletes everything.
      if (!path.replaceAll(UNKNOWN, "") || path.startsWith("-")) return false;
      const parts = this.absolute(path), own = this.absolute(this.home);
      if (parts.length && is_wild(parts.at(-1))) parts.pop(); // `~/.*` and `/*` hit the same as the folder itself.
      const [top, next] = parts;
      if (!parts.length) return true;
      if (parts.length === 1) return SYSTEM.some((name) => glob(top, name));
      if (parts.length === 2 && glob(top, "home")) return home;
      if (parts.length === 2 && DEEP.some(([a, b]) => glob(top, a) && glob(next, b))) return true;
      return home && parts.length === own.length && parts.every((part, i) => part === own[i]);
    }

    is_device(path) {
      const [top, name] = this.absolute(path);
      if (top === "dev") return name !== undefined && !DEVICES_WITHOUT_HARM.includes(name);
      return top === "proc" && name !== undefined && glob(name, "sysrq-trigger");
    }

    /** Whether the path leads to `~/.ssh` or the sudo rules. In running text only what looks like a path counts. */
    is_login(word, is_path) {
      const path = word.split(/[=:]/).at(-1);
      const literal = (part) => /[^*?[\].]/u.test(part);
      const named = (...names) => this.absolute(path).some((part) => literal(part) && names.some((name) => glob(part, name)));
      return named(".ssh", "authorized_keys", "authorized_keys2") && (is_path || path.includes("/") || !/^\p{Alphabetic}/u.test(path))
        || path.includes("authorized_keys")
        || (is_path || path.includes("/") || this.folder.startsWith("/etc")) && named("sudoers", "sudoers.d");
    }
  }

  class Command {
    words = [];
    /** Targets of `>` and `>>`. */
    targets = [];
    word = null;
    redirected = false;

    push(text) {
      this.word = (this.word ?? "") + text;
    }

    end_word() {
      if (this.word === null) return;
      const parts = [];
      braces(this.word, parts);
      (this.redirected ? this.targets : this.words).push(...parts);
      [this.word, this.redirected] = [null, false];
    }
  }

  /** `{rm,-rf,/}` are three words for the shell. */
  function braces(word, found) {
    // Long words are data, such as JSON, not commands.
    for (let open = word.indexOf("{"); open >= 0 && word.length < 4096; open = word.indexOf("{", open + 1)) {
      let depth = 0;
      const cuts = [open];
      for (let at = open; at < word.length; at++) {
        if (word[at] === "{") depth++;
        else if (word[at] === "}") depth--;
        else if (word[at] === "," && depth === 1) cuts.push(at);
        if (depth === 0) {
          if (cuts.length > 1 && found.length < 256) {
            cuts.push(at);
            for (let i = 1; i < cuts.length; i++) braces(word.slice(0, open) + word.slice(cuts[i - 1] + 1, cuts[i]) + word.slice(at + 1), found);
            return;
          }
          break;
        }
      }
    }
    found.push(word);
  }

  /** Characters such as `\x2f` and `\057` in `$'...'`. */
  function unescape_ansi(text) {
    const c = [...text];
    let out = "";
    for (let i = 0; i < c.length;) {
      if (c[i] !== "\\" || i + 1 === c.length) {
        out += c[i++];
        continue;
      }
      const kind = c[i + 1];
      const [radix, start, max] = kind === "x" ? [16, i + 2, 2] : kind === "u" ? [16, i + 2, 4] : kind === "U" ? [16, i + 2, 8]
        : kind >= "0" && kind <= "7" ? [8, i + 1, 3] : [0, i + 1, 0];
      let digits = "";
      while (digits.length < max && (radix === 16 ? /^[0-9a-f]$/i : /^[0-7]$/).test(c[start + digits.length] ?? "")) digits += c[start + digits.length];
      const code = digits ? parseInt(digits, radix) : -1;
      if (code >= 0 && code <= 0x10ffff && !(code >= 0xd800 && code <= 0xdfff)) out += String.fromCodePoint(code);
      else out += "ntrvf".includes(kind) ? " " : kind;
      i = digits ? start + digits.length : i + 2;
    }
    return out;
  }

  const base = (word) => word.split("/").at(-1);
  const is_name = (name) => /^[A-Za-z_][A-Za-z0-9_]*$/.test(name);

  /** A pattern that hits almost everything: `*`, `.*`, `?*`, `.[!.]*`. */
  function is_wild(part) {
    let group = false;
    for (const c of part) {
      if (c === "[") group = true;
      else if (c === "]") group = false;
      else if (!"*?.".includes(c) && !group) return false;
    }
    return /[*?[]/.test(part);
  }

  /** Whether a pattern with `*`, `?` and `[...]` matches the name. */
  function glob(pattern, name) {
    if (pattern.length > 64) return false;
    if (!pattern) return !name;
    const first = pattern[0], rest = pattern.slice(1);
    if (first === "*") return Array.from({ length: name.length + 1 }, (_, at) => at).some((at) => glob(rest, name.slice(at)));
    if (first === "?") return name !== "" && glob(rest, name.slice(1));
    if (first === "[") {
      const end = rest.indexOf("]");
      return name !== "" && glob(end < 0 ? "" : rest.slice(end + 1), name.slice(1));
    }
    return name.startsWith(first) && glob(rest, name.slice(1));
  }

  globalThis.StoopGuard = Guard;
})();
