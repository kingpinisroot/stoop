// Everything on the page around the demo: the dive at the top, the guard, the phrases, the charts and the tabs.
(() => {
  "use strict";

  const $ = (id) => document.getElementById(id);
  const calm = matchMedia("(prefers-reduced-motion: reduce)");
  const create = (tag, props = {}, ...children) => {
    const element = Object.assign(document.createElement(tag), props);
    element.append(...children);
    return element;
  };

  // The falcon dives from the top into the demo. Where it is depends only on how far you have scrolled, so it also flies back.
  const nav = $("nav"), hero = $("top"), flight = $("flight"), falcon = $("falcon");
  const ease = (x) => { x = Math.min(1, Math.max(0, x)); return x * x * (3 - 2 * x); };
  let queued = false, way = 1, fall = 0, tilt = 0, bend = 0;
  const dive = () => {
    queued = false;
    nav.classList.toggle("solid", scrollY > 24);
    if (calm.matches) return;
    const p = Math.max(0, scrollY / way);
    flight.style.visibility = p < 1 ? "" : "hidden";
    if (p >= 1) return;
    // It leans in first, then falls faster and faster. The path bends the way the falcon points.
    const lean = ease(p / 0.7), y = fall * (0.1 * p + 0.9 * p ** 2.8), x = y * (0.47 - bend * lean);
    falcon.style.transform = p ? `translate3d(${x.toFixed(1)}px, ${y.toFixed(1)}px, 0) rotate(${(tilt * lean).toFixed(2)}deg) scale(${(1 + 0.5 * ease(p)).toFixed(4)})` : "";
  };
  const measure = () => {
    flight.classList.toggle("live", !calm.matches);
    if (calm.matches) flight.style.visibility = falcon.style.transform = "";
    // It is gone shortly before a jump to the demo comes to rest.
    way = 0.92 * ($("demo").offsetTop - parseFloat(getComputedStyle(document.documentElement).scrollPaddingTop));
    fall = flight.clientHeight - falcon.offsetTop + falcon.offsetHeight * 0.35;
    // A phone is too narrow for the slope of the picture, so there it dives steeper.
    [tilt, bend] = flight.clientWidth > 860 ? [9, 0.13] : [15, 0.31];
    dive();
  };
  addEventListener("scroll", () => { if (!queued) { queued = true; requestAnimationFrame(dive); } }, { passive: true });
  addEventListener("resize", measure);
  calm.addEventListener("change", measure);
  new ResizeObserver(measure).observe(hero);
  measure();

  $("watch").addEventListener("click", () => setTimeout(StoopDemo.start, calm.matches ? 100 : 700));

  // Mark the section you are in.
  const links = new Map([...document.querySelectorAll("#menu a")].map((link) => [link.hash.slice(1), link]));
  const seen = new IntersectionObserver((entries) => {
    for (const { target, isIntersecting } of entries) {
      const link = links.get(target.id);
      if (isIntersecting) link.setAttribute("aria-current", "true");
      else link.removeAttribute("aria-current");
    }
  }, { rootMargin: "-45% 0px -54% 0px" });
  links.forEach((_, id) => seen.observe($(id)));

  // The guard
  const HOME = "/home/you";
  const TRIES = [
    ["rm -rf $HOME/", 1], ["r\\m -r\\f /", 1], ["{rm,-rf,/}", 1], ["X=rm; $X -rf /", 1], ["echo / | xargs rm -rf", 1], ["rm -rf $'\\x2f'", 1],
    ["cat x.iso > /dev/sdb", 1], [":(){ :|:& };:", 1], ["rm -rf ./target node_modules", 0], ["git push", 0], ["ls -la ~/.ssh", 0],
  ];
  let guard = new StoopGuard(HOME);
  const input = $("attempt");

  function verdict(why) {
    const set = (id, kind, text) => { $(id).className = kind; $(id).textContent = text; };
    const text = input.value;
    why ??= guard.copy().text(text);
    if (why) {
      set("v-guard", "blocked", `Blocked: ${why}.`);
      set("v-safe", "blocked", "The run ends. No approval helps.");
      set("v-full", "blocked", "The run ends. No approval helps.");
      return;
    }
    if (!text.trim()) {
      set("v-guard", "quiet", "Waiting for a command.");
      set("v-safe", "quiet", "");
      set("v-full", "quiet", "");
      return;
    }
    set("v-guard", "passes", "Lets it through.");
    for (const access of ["safe", "full"]) {
      // Even if the model claims that both steps are harmless
      const { plan } = StoopRules.planner(access);
      const type = plan("type", { target: "terminal", x: 1, y: 1, text, terminal: true, critical: false });
      const enter = plan("key", { keys: "Enter", critical: false });
      const [when, ask] = type.ask ? ["Asks before typing", type.ask] : ["Asks before Enter", enter.ask];
      set(`v-${access}`, ask ? "asks" : "passes", ask ? `${when}: ${ask.replace(/^Runs/, "runs").replace(/^The/, "the").replace(/([^.])$/, "$1.")}` : "Runs without a question.");
    }
  }

  $("tries").append(...TRIES.map(([text]) => {
    const button = create("button", { textContent: text });
    button.addEventListener("click", () => {
      guard = new StoopGuard(HOME);
      $("folder").textContent = "~$";
      input.value = text;
      verdict();
    });
    return button;
  }));
  input.addEventListener("input", () => verdict());
  input.addEventListener("keydown", (event) => {
    if (event.key !== "Enter" || !input.value) return;
    const next = guard.copy(), why = next.text(input.value) ?? next.enter();
    if (why) return verdict(why);
    guard = next;
    $("folder").textContent = guard.line ? ">" : `${guard.folder === HOME ? "~" : guard.folder.replace(`${HOME}/`, "~/")}$`;
    input.value = "";
    verdict();
  });
  verdict();

  // What the orb makes of a sentence
  const PHRASES = [
    ["Stoop, open the calculator.", "acting", "It starts.", "The name comes first, so this is for stoop."],
    ["Shall we get lunch?", "idle", "Nothing happens.", "Without the name it is ignored, so you can talk to others or think aloud."],
    ["That’s wrong, stop.", "idle", "The run ends at once.", "“Stop”, “cancel” and the like work with or without the name. What you say after that is dropped."],
    ["Pause", "paused", "The agent rests.", "The screen recording closes too. “Continue” or “Stoop” goes on."],
    ["Yes, allow it.", "asking", "It keeps waiting.", "Approvals need a click. Somebody else could have said yes."],
    ["Stoop, öffne den Rechner.", "acting", "Es startet.", "German works the same way, and stoop detects the language by itself."],
  ];
  const ear = new StoopOrb($("ear"), { cloud: true });
  let turn = 0;
  function listen([text, mood, title, why], button, at_once) {
    const now = ++turn;
    $("phrases").querySelectorAll("button").forEach((other) => other.setAttribute("aria-pressed", String(other === button)));
    const settle = () => {
      if (now !== turn) return;
      ear.show(mood, mood === "acting");
      $("ear-title").textContent = title;
      $("ear-text").textContent = why;
    };
    if (at_once) return settle();
    ear.show("listening");
    ear.hear(0.6);
    $("ear-title").textContent = "Listening";
    $("ear-text").textContent = "";
    setTimeout(settle, 900);
  }
  const phrases = PHRASES.map((phrase) => {
    const button = create("button", { textContent: `“${phrase[0]}”`, lang: phrase[0].includes("ö") ? "de" : "en" });
    button.addEventListener("click", () => listen(phrase, button));
    return button;
  });
  $("phrases").append(...phrases);
  listen(PHRASES[0], phrases[0], true);

  // Version 0.2 against 0.3, from the README
  const LANES = [
    ["Form with six fields", "Gemini 3.5 Flash-Lite", [28.1, 6.7], [7.8, 2.0]],
    ["All five tasks", "Gemini 3.5 Flash-Lite", [9.8, 3.4], [6.1, 2.2]],
    ["All five tasks", "DeepSeek", [6.0, 3.1], [4.7, 2.4]],
  ];
  const LONGEST = 30, bars = [];
  $("lanes").append(...LANES.map(([name, model, before, after]) => create("div", { className: "lane" },
    create("p", {}, create("b", { textContent: name }), create("span", { textContent: model })),
    create("div", { className: "bars" }, ...[["old", before], ["new", after]].map(([kind, [seconds, requests]]) => {
      const fill = create("i", { className: kind }), value = create("b"), about = create("span", { textContent: `${requests.toFixed(1)} requests` });
      bars.push({ fill, value, about, seconds });
      return create("div", { className: "bar-row", title: `Version ${kind === "old" ? "0.2" : "0.3"}: ${seconds.toFixed(1)} s, ${requests.toFixed(1)} requests per task` }, fill, value, about);
    })))));
  let race = 0;
  const draw = (time) => {
    for (const { fill, value, about, seconds } of bars) {
      const now = Math.min(time, seconds);
      fill.style.width = `${(now / LONGEST) * 100}%`;
      value.textContent = `${now.toFixed(1)} s`;
      about.style.opacity = time >= seconds ? 1 : 0;
    }
  };
  draw(Infinity);
  $("replay").addEventListener("click", () => {
    const id = ++race, button = $("replay");
    if (button.dataset.running) {
      delete button.dataset.running;
      button.textContent = "Replay in real time";
      return draw(Infinity);
    }
    button.dataset.running = "1";
    button.textContent = "Skip";
    const start = performance.now();
    const tick = () => {
      if (id !== race) return;
      const time = (performance.now() - start) / 1000;
      draw(time);
      if (time < Math.max(...bars.map(({ seconds }) => seconds))) return requestAnimationFrame(tick);
      delete button.dataset.running;
      button.textContent = "Replay in real time";
    };
    tick();
  });

  // Clicks that hit a small target, from the README
  const HITS = [
    ["DeepSeek", [["1280×720", 24, 36], ["1600×900", 66, 72, true], ["1920×1080", 40, 72]]],
    ["Gemini, in a form", [["1280×720", 20, 24], ["1600×900", 24, 24], ["1920×1080", 24, 24, true]]],
  ];
  $("hits").append(...HITS.map(([model, sizes]) => create("div", { className: "model" }, create("h4", { textContent: model }),
    ...sizes.map(([size, hit, all, used]) => create("div", { className: used ? "size used" : "size" },
      create("p", {}, create("b", { textContent: size }), create("span", { textContent: `${hit} of ${all}` }), used ? create("em", { textContent: "used by stoop" }) : ""),
      create("div", { className: "marks", role: "img", ariaLabel: `${hit} of ${all} clicks hit the target` },
        ...Array.from({ length: all }, (_, i) => create("i", { className: i < hit ? "hit" : "miss" }))))))));

  // Tabs and copy buttons
  const tabs = [...document.querySelectorAll("#ways [role=tab]")];
  const choose = (tab) => tabs.forEach((other) => {
    other.setAttribute("aria-selected", String(other === tab));
    other.tabIndex = other === tab ? 0 : -1;
    $(other.getAttribute("aria-controls")).hidden = other !== tab;
  });
  tabs.forEach((tab, i) => {
    tab.addEventListener("click", () => choose(tab));
    tab.addEventListener("keydown", ({ key }) => {
      const step = { ArrowRight: 1, ArrowLeft: -1 }[key];
      if (!step) return;
      const next = tabs[(i + step + tabs.length) % tabs.length];
      choose(next);
      next.focus();
    });
  });
  document.querySelectorAll(".copy").forEach((button) => button.addEventListener("click", async () => {
    const pre = button.nextElementSibling;
    try {
      await navigator.clipboard.writeText(`${pre.textContent}\n`);
      button.textContent = "Copied";
    } catch {
      // Without permission for the clipboard, at least the text is selected.
      getSelection().selectAllChildren(pre);
      button.textContent = "Selected";
    }
    setTimeout(() => { button.textContent = "Copy"; }, 1600);
  }));
})();
