// The two orbs of stoop, drawn like in ui/src/orb.rs: the round one of the control center and the floating cloud.
// As there, a clock only runs while something moves.
(() => {
  "use strict";

  const TAU = Math.PI * 2, RADIUS = 46, SETTLE = 0.07;
  const DANGER = [201, 52, 58];
  const COLORS = {
    idle: [[167, 139, 250], [91, 63, 214]], listening: [[208, 189, 255], [124, 92, 255]], speaking: [[208, 189, 255], [124, 92, 255]],
    thinking: [[155, 166, 255], [74, 60, 200]], acting: [[226, 155, 255], [138, 63, 214]], asking: [[245, 180, 84], [168, 102, 30]],
    paused: [[167, 159, 186], [91, 63, 214]], locked: [[240, 106, 110], DANGER],
  };
  const GLOW = { idle: 0.45, paused: 0.45, locked: 0.6 };
  const ICONS = { idle: "mic", listening: "mic", thinking: "dots", acting: "pointer", asking: "question", paused: "pause", speaking: "wave", locked: "lock" };
  const ACTIVITY = { listening: "Listening", acting: "Working", thinking: "Thinking", speaking: "Speaking", asking: "Confirm", paused: "Paused" };
  const MOVES = ["listening", "thinking", "acting", "asking", "speaking"];
  const calm = matchMedia("(prefers-reduced-motion: reduce)");
  const rgba = ([r, g, b], a) => `rgba(${r},${g},${b},${a})`;

  class Orb {
    constructor(canvas, { cloud = false } = {}) {
      this.canvas = canvas;
      this.cloud = cloud;
      this.mood = "idle";
      this.still = false;
      [this.light, this.dark] = COLORS.idle;
      this.glow = GLOW.idle;
      this.level = this.loudness = this.time = 0;
      this.frame = 0;
      // Off the screen nothing is drawn either.
      this.seen = true;
      new IntersectionObserver(([entry]) => { this.seen = entry.isIntersecting; this.wake(); }).observe(canvas);
      new ResizeObserver(() => this.draw()).observe(canvas);
      document.fonts?.ready.then(() => this.draw());
    }

    show(mood, still = false) {
      if (this.mood === mood && this.still === still) return;
      [this.mood, this.still] = [mood, still];
      if (mood !== "listening") this.loudness = 0;
      if (calm.matches || still) this.settle();
      this.wake();
      this.draw();
    }

    hear(level) {
      this.loudness = level;
    }

    settle() {
      this.time = 0;
      [this.light, this.dark] = COLORS[this.mood];
      [this.glow, this.level] = [GLOW[this.mood] ?? 1, this.loudness];
    }

    get is_moving() {
      const [light, dark] = COLORS[this.mood];
      const settled = this.light === light && this.dark === dark && Math.abs(this.glow - (GLOW[this.mood] ?? 1)) < 0.01 && this.level === this.loudness;
      return this.seen && !calm.matches && !this.still && (MOVES.includes(this.mood) || !settled);
    }

    wake() {
      if (this.frame || !this.is_moving) return;
      let last;
      const tick = (now) => {
        const seconds = Math.min((now - (last ?? now - 16)) / 1000, 0.1);
        last = now;
        this.tick(seconds);
        this.draw();
        this.frame = this.is_moving ? requestAnimationFrame(tick) : 0;
      };
      this.frame = requestAnimationFrame(tick);
    }

    tick(seconds) {
      this.time += seconds;
      const rest = 0.5 ** (seconds / SETTLE), [light, dark] = COLORS[this.mood];
      const near = (from, to, close) => (Math.abs(from - to) < close ? to : to + (from - to) * rest);
      const blend = (from, to) => {
        const next = from.map((value, i) => near(value, to[i], 1));
        return next.every((value, i) => value === to[i]) ? to : next;
      };
      [this.light, this.dark] = [blend(this.light, light), blend(this.dark, dark)];
      this.glow = near(this.glow, GLOW[this.mood] ?? 1, 0.004);
      this.level = near(this.level, this.loudness, 0.004);
    }

    draw() {
      const { canvas } = this, { clientWidth: width, clientHeight: height } = canvas;
      if (!width) return;
      const ratio = Math.min(devicePixelRatio || 1, 3);
      if (canvas.width !== Math.round(width * ratio)) [canvas.width, canvas.height] = [Math.round(width * ratio), Math.round(height * ratio)];
      const g = canvas.getContext("2d"), scale = Number(canvas.dataset.scale ?? 1);
      g.setTransform(ratio * scale, 0, 0, ratio * scale, (width / 2) * ratio, (height / 2) * ratio);
      g.clearRect(-width, -height, 2 * width, 2 * height);
      [g.lineCap, g.lineJoin] = ["round", "round"];
      if (this.cloud) this.#cloud(g);
      else this.#round(g);
    }

    get is_waving() {
      return ["listening", "speaking", "asking"].includes(this.mood);
    }

    get voice() {
      return this.mood === "speaking" ? 0.3 + 0.2 * Math.sin(this.time * 7) * Math.cos(this.time * 2.3) : this.level;
    }

    #cloud(g) {
      const ink = [25, 43, 74], pulse = this.is_waving ? 1.4 * Math.sin(this.time * 3) + 3 * this.voice : 0;
      // Six rounded lobes, with a soft glass rim around the blue core.
      const cloud = (radius, y = 0) => {
        g.beginPath();
        for (let i = 0; i < 96; i++) {
          const t = (TAU * i) / 96, wave = Math.cos(6 * (t - 0.16)), r = radius * (1 + 0.064 * wave - 0.014 * (2 * wave * wave - 1));
          g.lineTo(Math.cos(t) * r, y + Math.sin(t) * r);
        }
        g.closePath();
      };
      const radius = 32 + pulse;
      g.fillStyle = rgba(ink, 0.025);
      for (let i = 0; i < 10; i++) { cloud(radius + i, 3); g.fill(); }
      const [top, bottom] = this.mood === "locked" ? ["rgb(255,215,210)", "rgb(240,118,128)"] : ["rgb(193,232,255)", "rgb(126,157,221)"];
      const body = g.createLinearGradient(-7, -30, 7, 30);
      body.addColorStop(0, top);
      body.addColorStop(1, bottom);
      cloud(radius);
      g.fillStyle = body;
      g.fill();
      for (let i = 0; i < 10; i++) {
        cloud(radius - i * 0.53);
        [g.strokeStyle, g.lineWidth] = [`rgba(255,255,255,${0.085 - i * 0.007})`, 2 + i];
        g.stroke();
      }
      cloud(radius);
      [g.strokeStyle, g.lineWidth] = ["rgba(255,255,255,0.9)", 1.5];
      g.stroke();
      icon(g, ["idle", "listening"].includes(this.mood) ? "pointer" : ICONS[this.mood], 25, rgba(ink, 1), this.time);

      const label = ACTIVITY[this.mood];
      if (!label) return;
      const pill = (y) => { g.beginPath(); g.roundRect(-59, 52 + y - 18, 118, 36, 18); };
      g.fillStyle = rgba(ink, 0.035);
      for (let i = 1; i < 7; i++) { pill(i); g.fill(); }
      pill(0);
      [g.fillStyle, g.strokeStyle, g.lineWidth] = ["#fff", rgba(ink, 0.12), 1];
      g.fill();
      g.stroke();
      [g.fillStyle, g.font, g.textAlign, g.textBaseline] = [rgba(ink, 1), '14px "Adwaita Sans", sans-serif', "center", "middle"];
      g.fillText(label, -14, 53);
      g.fillStyle = "rgb(13,18,29)";
      g.beginPath(); g.arc(41, 52, 13, 0, TAU); g.fill();
      g.fillStyle = "#fff";
      g.beginPath(); g.roundRect(36, 47, 10, 10, 2.5); g.fill();
    }

    #round(g) {
      const { light, dark, mood, time } = this;
      const disc = (radius, x = 0, y = 0) => { g.beginPath(); g.arc(x, y, Math.max(radius, 0), 0, TAU); };
      const breath = MOVES.includes(mood) ? 1 + 0.05 * Math.sin(time * 2.2) : 1, reach = RADIUS * (0.72 + 0.25 * this.level) * breath;
      for (let step = 0; step < 24; step++) {
        const part = step / 24;
        disc(RADIUS + reach * (1 - part));
        g.fillStyle = rgba(dark, 0.028 * this.glow * (0.4 + part));
        g.fill();
      }
      if (mood === "acting") {
        for (let ring = 0; ring < 2; ring++) {
          const age = (time / 1.6 + ring / 2) % 1;
          disc(RADIUS + 34 * age);
          [g.strokeStyle, g.lineWidth] = [rgba(light, 0.45 * (1 - age)), 2];
          g.stroke();
        }
      }
      if (this.is_waving) {
        const swing = 2.5 + 15 * this.voice;
        for (const [turn, alpha] of [[0, 0.3], [2.1, 0.18]]) {
          g.beginPath();
          for (let step = 0; step < 96; step++) {
            const angle = (step / 96) * TAU, wave = Math.sin(angle * 3 + time * 2.6 + turn) * 0.55 + Math.sin(angle * 5 - time * 3.7 + turn) * 0.45;
            const radius = RADIUS + 3 + swing * 0.6 + swing * 0.5 * wave;
            g.lineTo(Math.cos(angle) * radius, Math.sin(angle) * radius);
          }
          g.closePath();
          g.fillStyle = rgba(light, alpha);
          g.fill();
        }
      }
      const body = g.createLinearGradient(-RADIUS * 0.7, -RADIUS * 0.8, RADIUS * 0.7, RADIUS * 0.8);
      body.addColorStop(0, rgba(light, 1));
      body.addColorStop(1, rgba(dark, 1));
      disc(RADIUS);
      g.fillStyle = body;
      g.fill();
      // A highlight at the top left turns the disc into an orb.
      g.fillStyle = "rgba(255,255,255,0.022)";
      for (let step = 0; step < 8; step++) { disc(RADIUS * (0.52 - 0.055 * step), -RADIUS * 0.28, -RADIUS * 0.34); g.fill(); }
      if (mood === "thinking") {
        [g.strokeStyle, g.lineWidth] = [rgba(light, 0.8), 3];
        for (let arm = 0; arm < 3; arm++) {
          const start = time * 3 + (arm * TAU) / 3;
          g.beginPath(); g.arc(0, 0, RADIUS + 9, start, start + 1); g.stroke();
        }
      }
      icon(g, ICONS[mood], 34, "rgba(255,255,255,0.96)", time);
    }
  }

  /** Drawn in a 24 x 24 grid around the center. */
  function icon(g, name, size, color, time) {
    const deg = Math.PI / 180;
    g.save();
    g.scale(size / 24, size / 24);
    g.translate(-12, -12);
    [g.fillStyle, g.strokeStyle, g.lineWidth] = [color, color, 2];
    const lines = (...points) => { g.beginPath(); points.forEach(([x, y]) => g.lineTo(x, y)); g.stroke(); };
    const arc = (x, y, radius, from, to) => { g.beginPath(); g.arc(x, y, radius, from * deg, to * deg); g.stroke(); };
    const square = (x, y, width, height, radius) => { g.beginPath(); g.roundRect(x, y, width, height, radius); g.fill(); };
    const dot = (x, y, radius) => { g.beginPath(); g.arc(x, y, radius, 0, TAU); g.fill(); };
    switch (name) {
      case "mic": square(9, 2, 6, 13, 3); arc(12, 11, 7, 0, 180); lines([12, 18], [12, 22]); break;
      case "dots": for (let i = 0; i < 3; i++) dot(5 + 7 * i, 12 - Math.max(Math.sin(time * 5 - i * 0.9), 0) * 2.5, 2); break;
      case "pointer": g.beginPath(); [[5, 3], [19.5, 11], [12.6, 12.9], [9.2, 19.5]].forEach(([x, y]) => g.lineTo(x, y)); g.closePath(); g.fill(); g.stroke(); break;
      case "question": arc(12, 8, 4, -170, 60); lines([14, 11.46], [12, 13.2], [12, 15]); dot(12, 19.5, 1.5); break;
      case "pause": square(6, 5, 4, 14, 1.5); square(14, 5, 4, 14, 1.5); break;
      case "wave": [[4, 2], [8, 6], [12, 9], [16, 6], [20, 2]].forEach(([x, half]) => lines([x, 12 - half], [x, 12 + half])); break;
      case "lock": square(4, 11, 16, 10, 2.5); arc(12, 7.5, 4.5, 180, 360); lines([7.5, 7.5], [7.5, 11]); lines([16.5, 7.5], [16.5, 11]); break;
    }
    g.restore();
  }

  globalThis.StoopOrb = Orb;
})();
