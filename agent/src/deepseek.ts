// DeepSeek über die OpenAI-kompatible Chat-API, im gemessenen Fast Path: ohne Thinking, Temperatur 0.
import { setTimeout as sleep } from "node:timers/promises";
import type { Image, Provider, Reply, Request, Turn } from "./provider.ts";

const ATTEMPTS = 3;

type ToolCall = { id: string; type: "function"; function: { name: string; arguments: string } };

/** HTTP 4xx: Noch einmal dasselbe zu schicken hilft nicht. */
class Refused extends Error {}

export class DeepSeek implements Provider {
  #key: string;
  #base: string;
  #silence: number;

  constructor(key: string, base = "https://api.deepseek.com", silence_ms = 30_000) {
    this.#key = key;
    this.#base = base;
    this.#silence = silence_ms;
  }

  async next({ system, tools, turns }: Request, signal: AbortSignal): Promise<Reply> {
    const start = performance.now();
    const body = JSON.stringify({
      model: "deepseek-flash", thinking: { type: "disabled" }, temperature: 0, max_tokens: 8192, stream: true,
      tools: tools.map((tool) => ({ type: "function", function: tool })),
      messages: [{ role: "system", content: system }, ...turns.map(message)],
    });
    for (let attempt = 1; ; attempt++) {
      try {
        return await this.#ask(body, start, signal);
      } catch (error) {
        if (signal.aborted || error instanceof Refused || attempt === ATTEMPTS) throw error;
        await sleep(attempt * 1000, undefined, { signal });
      }
    }
  }

  async #ask(body: string, start: number, signal: AbortSignal): Promise<Reply> {
    const ms = () => Math.round(performance.now() - start);
    const stalled = new AbortController();
    const watchdog = setTimeout(() => stalled.abort(new Error("DeepSeek stopped sending data")), this.#silence);
    let text = "", rest = "", finish = "connection lost", ttft_ms = 0, usage: any;
    const calls: ToolCall[] = [];

    const read = (line: string) => {
      if (!line.startsWith("data: ") || line === "data: [DONE]") return; // Der Rest sind Lebenszeichen.
      watchdog.refresh();
      const data = JSON.parse(line.slice(6));
      if (data.error) throw new Error(`DeepSeek: ${data.error.message}`);
      const { delta = {}, finish_reason } = data.choices?.[0] ?? {};
      if (delta.content || delta.tool_calls) ttft_ms ||= ms();
      text += delta.content ?? "";
      for (const part of delta.tool_calls ?? []) {
        const call = (calls[part.index] ??= { id: part.id, type: "function", function: { name: part.function.name, arguments: "" } });
        call.function.arguments += part.function?.arguments ?? "";
      }
      finish = finish_reason ?? finish;
      usage = data.usage ?? usage;
    };

    try {
      const response = await fetch(`${this.#base}/chat/completions`, {
        method: "POST", body, signal: AbortSignal.any([signal, stalled.signal]),
        headers: { "content-type": "application/json", authorization: `Bearer ${this.#key}` },
      });
      if (!response.ok || !response.body) {
        const Kind = response.status < 500 && response.status !== 429 ? Refused : Error;
        throw new Kind(`DeepSeek returned HTTP ${response.status}: ${(await response.text()).slice(0, 300)}`);
      }
      const decoder = new TextDecoder();
      for await (const chunk of response.body) {
        const lines = (rest + decoder.decode(chunk, { stream: true })).split("\n");
        rest = lines.pop()!;
        lines.forEach(read);
      }
    } finally {
      clearTimeout(watchdog);
    }
    // `length` und `content_filter` sind auch ein Ende, aber mit einer Antwort, über die sich reden lässt.
    if (!usage || !["stop", "tool_calls", "length", "content_filter"].includes(finish)) {
      throw new Error(`DeepSeek cut off the answer (${finish})`);
    }

    const parsed = calls.map((call) => {
      let args: unknown;
      try {
        args = JSON.parse(call.function.arguments);
      } catch {
        call.function.arguments = "{}"; // Kaputtes JSON im Verlauf könnte die nächste Anfrage scheitern lassen.
      }
      return { id: call.id, name: call.function.name, args };
    });
    return {
      text, calls: parsed, raw: { role: "assistant", content: text, tool_calls: calls.length ? calls : undefined },
      ttft_ms, total_ms: ms(),
      tokens: { input: usage.prompt_tokens, cached: usage.prompt_cache_hit_tokens ?? 0, output: usage.completion_tokens },
    };
  }
}

function message(turn: Turn): unknown {
  if (turn.role === "assistant") return turn.raw;
  const content = turn.image ? [{ type: "text", text: turn.text }, picture(turn.image)] : turn.text;
  return turn.role === "tool" ? { role: "tool", tool_call_id: turn.id, content } : { role: "user", content };
}

const picture = ({ mime, data }: Image) => ({ type: "image_url", image_url: { url: `data:${mime};base64,${data}` } });
