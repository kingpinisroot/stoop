// Fast-path benchmark: How fast does an executable click action come back, and does it hit?
// Call: npm run bench
//
// 1. Hit rate: all targets in all variants, in parallel.
// 2. Latency: thinking off/low alternating and one after another, so uploads do not slow each other down.
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const BASE = process.env.DEEPSEEK_BASE_URL ?? "https://api.deepseek.com";
const KEY = process.env.DEEPSEEK_API_KEY;
if (!KEY) throw new Error("DEEPSEEK_API_KEY fehlt. Bitte in .env eintragen.");
const ROUNDS = 3;

const dir = import.meta.dirname;
const { width, height, targets } = JSON.parse(readFileSync(join(dir, "targets.json"), "utf8")) as {
  width: number; height: number; targets: { image: string; task: string; x: number; y: number; w: number; h: number }[];
};
const image = (name: string, ext: "jpg" | "png") =>
  `data:image/${ext === "jpg" ? "jpeg" : "png"};base64,${readFileSync(join(dir, `${name}.${ext}`)).toString("base64")}`;

const OFF = { thinking: { type: "disabled" } };
const LOW = { thinking: { type: "enabled" }, reasoning_effort: "low" };
type Variant = { name: string; body: object; coords: "px" | "rel"; ext: "jpg" | "png" };
const VARIANTS: Variant[] = [
  { name: "aus", body: OFF, coords: "px", ext: "jpg" },
  { name: "aus, temp 0", body: { ...OFF, temperature: 0 }, coords: "px", ext: "jpg" },
  { name: "aus, temp 0, PNG", body: { ...OFF, temperature: 0 }, coords: "px", ext: "png" },
  { name: "aus, temp 0, Tausendstel", body: { ...OFF, temperature: 0 }, coords: "rel", ext: "jpg" },
  { name: "low", body: LOW, coords: "px", ext: "jpg" },
];
const LATENCY = [VARIANTS[1], VARIANTS[4]];

type Run = {
  phase: string; variant: string; target: number; error?: string; ttft_ms?: number; action_ms?: number;
  x?: number; y?: number; off_px?: number; hit?: boolean; prompt_tokens?: number; cached_tokens?: number; output_tokens?: number;
};

async function ask(phase: string, v: Variant, target: number): Promise<Run> {
  const run: Run = { phase, variant: v.name, target };
  const t = targets[target];
  const axis = (name: string, size: number) => ({ type: "integer", description: v.coords === "px"
    ? `${name} in screenshot pixels, 0 to ${size - 1}` : `${name} in thousandths of the screenshot size, 0 to 999` });
  const body = JSON.stringify({
    model: "deepseek-flash", stream: true, max_tokens: 4096, ...v.body,
    tools: [{ type: "function", function: {
      name: "click", description: "Click the left mouse button at one point of the screenshot.",
      parameters: { type: "object", required: ["x", "y"], properties: { x: axis("x", width), y: axis("y", height) } },
    } }],
    messages: [
      { role: "system", content: `You operate a Linux desktop. The screenshot is ${width}x${height} pixels. Call the click tool exactly once, aiming at the center of the requested element. Do not answer with text.` },
      // The ID comes before the picture so that, as in the real loop, it does not come from the prompt cache.
      { role: "user", content: [{ type: "text", text: `[step ${crypto.randomUUID()}] ${t.task}` }, { type: "image_url", image_url: { url: image(t.image, v.ext) } }] },
    ],
  });
  const start = performance.now();
  const ms = () => Math.round(performance.now() - start);
  try {
    const res = await fetch(`${BASE}/chat/completions`, {
      method: "POST", body, signal: AbortSignal.timeout(60_000),
      headers: { "content-type": "application/json", authorization: `Bearer ${KEY}` },
    });
    if (!res.ok || !res.body) throw new Error(`HTTP ${res.status}: ${(await res.text()).slice(0, 200)}`);

    let args = "", buffer = "", usage: any;
    const decoder = new TextDecoder();
    for await (const chunk of res.body) {
      buffer += decoder.decode(chunk as Uint8Array, { stream: true });
      const lines = buffer.split("\n");
      buffer = lines.pop()!;
      for (const line of lines) {
        if (!line.startsWith("data: ") || line === "data: [DONE]") continue;
        const data = JSON.parse(line.slice(6));
        const delta = data.choices?.[0]?.delta ?? {};
        if (delta.reasoning_content || delta.content || delta.tool_calls) run.ttft_ms ??= ms();
        args += delta.tool_calls?.[0]?.function?.arguments ?? "";
        usage = data.usage ?? usage;
      }
    }
    run.action_ms = ms();
    run.prompt_tokens = usage?.prompt_tokens;
    run.cached_tokens = usage?.prompt_cache_hit_tokens;
    run.output_tokens = usage?.completion_tokens;

    if (!args) throw new Error("kein Tool-Call in der Antwort");
    const p = JSON.parse(args);
    run.x = v.coords === "px" ? p.x : (p.x / 1000) * width;
    run.y = v.coords === "px" ? p.y : (p.y / 1000) * height;
    run.off_px = Math.round(Math.hypot(run.x! - (t.x + t.w / 2), run.y! - (t.y + t.h / 2)) * 10) / 10;
    run.hit = run.x! >= t.x && run.x! <= t.x + t.w && run.y! >= t.y && run.y! <= t.y + t.h;
  } catch (e) {
    run.error = e instanceof Error ? e.message : String(e);
  }
  return run;
}

const quantile = (values: number[], q: number) => values.length
  ? values.toSorted((a, b) => a - b)[Math.min(values.length - 1, Math.floor(values.length * q))] : NaN;

const first = await ask("warmup", VARIANTS[0], 0);
if (first.error) { console.error(`Abbruch beim Aufwärmen: ${first.error}`); process.exit(1); }

const accuracy = await Promise.all(Array.from({ length: ROUNDS }).flatMap(() =>
  VARIANTS.flatMap((v) => targets.map((_, i) => ask("accuracy", v, i)))));
const latency: Run[] = [];
for (let i = 0; i < targets.length; i++) {
  for (const v of i % 2 ? LATENCY : LATENCY.toReversed()) latency.push(await ask("latency", v, i));
}

console.log(`\nTrefferquote (${targets.length} Ziele, je ${ROUNDS} Durchgänge)`);
console.table(Object.fromEntries(VARIANTS.map((v) => {
  const runs = accuracy.filter((r) => r.variant === v.name), off = runs.filter((r) => !r.error).map((r) => r.off_px!);
  return [v.name, { treffer: `${runs.filter((r) => r.hit).length}/${runs.length}`, "abstand median px": quantile(off, 0.5), "p90": quantile(off, 0.9), max: Math.max(...off), fehler: runs.length - off.length }];
})));
console.log("Latenz nacheinander, in ms");
console.table(Object.fromEntries(LATENCY.map((v) => {
  const ok = latency.filter((r) => r.variant === v.name && !r.error), a = ok.map((r) => r.action_ms!), f = ok.map((r) => r.ttft_ms!);
  return [v.name, { "ttft median": quantile(f, 0.5), "ttft max": Math.max(...f), "aktion median": quantile(a, 0.5), "aktion p90": quantile(a, 0.9), "aktion max": Math.max(...a),
    "unter 2 s": `${a.filter((ms) => ms < 2000).length}/${a.length}`, treffer: `${ok.filter((r) => r.hit).length}/${ok.length}`, "input tok": quantile(ok.map((r) => r.prompt_tokens ?? 0), 0.5), "davon cache": quantile(ok.map((r) => r.cached_tokens ?? 0), 0.5), "output tok": quantile(ok.map((r) => r.output_tokens ?? 0), 0.5) }];
})));
for (const [i, t] of targets.entries()) {
  const miss = [...accuracy, ...latency].filter((r) => r.target === i && !r.hit);
  if (miss.length) console.log(`${t.task} (soll ${Math.round(t.x + t.w / 2)},${Math.round(t.y + t.h / 2)}): ${miss.map((r) => `${r.variant} ${r.error ?? `${Math.round(r.x!)},${Math.round(r.y!)}`}`).join(" | ")}`);
}

mkdirSync(join(dir, "../results"), { recursive: true });
const file = join(dir, "../results", `fastpath-${new Date().toISOString().replace(/[:.]/g, "-")}.json`);
writeFileSync(file, JSON.stringify({ at: new Date().toISOString(), accuracy, latency }, null, 1));
console.log(`Rohdaten: ${file}`);
