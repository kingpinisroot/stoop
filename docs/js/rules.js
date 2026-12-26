// The fixed rules for when a human is asked first, ported from agent/src/tools.ts as far as this page needs them: it
// never drags, holds or scrolls. They work on top of what the
// model says about its own actions. If the two ever disagree, tools.ts is right.
(() => {
  "use strict";

  const CLICKS = {
    left: ["Click", "left", 1], double: ["Double-click", "left", 2], triple: ["Triple-click", "left", 3],
    right: ["Right-click", "right", 1], middle: ["Middle-click", "middle", 1],
  };

  const any = (...parts) => new RegExp(parts.map((part) => part.source).join("|"), "i");

  /** Labels that are asked about even with full access: something gets lost or it costs money. */
  const DESTRUCTIVE = any(
    /löschen|entfernen|papierkorb|leeren|verwerfen|überschreiben|zurücksetzen|formatieren|kündigen|deinstallieren/,
    /bestellen|bezahlen|überweisen|\b(kaufen|buchen)\b/,
    /\b(delete|remove|erase|wipe|trash|discard|overwrite|reset|uninstall|buy|purchase|order|pay|checkout|transfer)\b/,
    /\bformat\s+(disk|drive|partition|volume|usb|sd)\b|^\W*(button|knopf|schaltfläche)?\W*format\W*$/,
  );

  /** On top of that, without full access, anything that reaches others is asked about. */
  const TARGETS = any(
    DESTRUCTIVE,
    /installieren|senden\b|schicken\b|einreichen|veröffentlichen|freigeben|\b(posten|teilen)\b/,
    /\b(send|submit|publish|share|install)\b/,
  );

  /** Says nothing about what happens. With full access, whether the model considers the click critical then counts. */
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

  /** Translates clicks, keys and text into steps for the daemon, and says which of them need a yes. */
  function planner(access = "safe") {
    const full = access === "full";
    /** Texts that can be in a terminal without Enter having run them. */
    let typed = [];
    /** Whether the last spot that was really clicked or typed in was the terminal. */
    let inside = false;

    return {
      plan(name, args) {
        const step = describe(name, args), { done } = step;
        return {
          ...step,
          done: () => {
            done?.();
            if (step.at) inside = name === "type" && Boolean(args.terminal);
          },
        };
      },
    };

    function describe(name, a) {
      // If the entry is missing, the step counts as critical.
      const flagged = a.critical === false ? undefined : "The model marks this as critical.";
      const place = a.target ? short(String(a.target), 60) : "an unnamed spot";
      const unnamed = a.target ? undefined : "The model does not say what is there.";

      switch (name) {
        case "click": {
          const { x, y } = a;
          const [verb, button, count] = CLICKS[a.kind] ?? CLICKS.left;
          const target = String(a.target ?? "");
          const rule = (full ? DESTRUCTIVE : TARGETS).test(target) ? "This may be hard to undo." : undefined;
          const unclear = full ? (!target || VAGUE.test(target)) && flagged || undefined : unnamed ?? flagged;
          return { label: `${verb} on ${place} at ${x},${y}`, at: [x, y], ask: rule ?? unclear, run: [["input.pointer", { action: "click", x, y, button, count }]] };
        }
        case "key": {
          const keys = String(a.keys).toLowerCase().split("+").map((key) => key.trim().replace(/_[lr]$/, ""));
          const has = (...names) => names.some((key) => keys.includes(key));
          const enter = has("enter", "return", "kp_enter", "iso_enter", "linefeed"), ctrl = has("ctrl", "control", "strg"), alt = has("alt", "option");
          // These three also submit the line in a shell.
          const runs = enter || ctrl && has("j", "m", "o");
          const lines = [...typed], command = lines.map(({ text }) => text).join(" ");
          let rule;
          if (full) {
            if (runs && COMMANDS.test(command)) rule = `Runs in the terminal: ${short(command, 200)}`;
            else if (has("delete", "del", "kp_delete") && (flagged || has("shift"))) rule = "This often deletes something.";
          } else if (runs && command) rule = `Runs in the terminal: ${short(command, 200)}`;
          else if (has("delete", "del", "kp_delete")) rule = "This often deletes something.";
          else if (enter && ctrl) rule = "This often sends something.";
          else if (alt && has("f4") || ctrl && has("q")) rule = "This closes a program.";
          else if (alt && has("f2")) rule = "This opens a prompt that runs commands.";
          const done = enter ? () => { if (inside) typed = typed.filter((line) => !lines.includes(line)); } : undefined;
          return { label: `Press ${a.keys}`, ask: rule ?? (full ? undefined : flagged), run: [["input.key", { keys: a.keys }]], done };
        }
        case "type": {
          const { x, y } = a, text = String(a.text);
          if (a.terminal) typed.push({ text });
          let rule;
          if (COMMANDS.test(text)) rule = "The text contains a command that can change a lot.";
          else if (!full && a.terminal && /[\r\n]/.test(text)) rule = "A line break can run the command in the terminal right away.";
          const run = [["input.pointer", { action: "click", x, y }]];
          if (a.replace && !a.terminal) run.push(["input.key", { keys: "ctrl+a" }]);
          run.push(["input.text", { text: a.text, paste_keys: a.terminal ? "ctrl+shift+v" : "ctrl+v" }]);
          return { label: `Type into ${place}: ${short(text, 100)}`, at: [x, y], ask: rule ?? (full ? undefined : unnamed ?? flagged), run };
        }
      }
    }
  }

  /** Beginning and end in one line. What is missing is named, so nobody allows something unseen. */
  function short(text, max) {
    const line = text.trim().replace(/\s+/g, " ");
    if (line.length <= max) return `“${line}”`;
    const half = Math.floor(max / 2);
    return `“${line.slice(0, half)} […] ${line.slice(-half)}” (${text.length} characters)`;
  }

  globalThis.StoopRules = { planner, short };
})();
