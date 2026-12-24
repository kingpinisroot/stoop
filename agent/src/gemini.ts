// Gemini über Googles OpenAI-kompatible Schnittstelle.
import { Chat, type Connection } from "./chat.ts";
import type { Reply, Request, Tool } from "./provider.ts";

// Ohne Pflicht zum Aufruf kündigt das Modell oft nur an, was es tun will, und das sähe aus wie das Ergebnis.
// Mit ihr schreibt es keinen Text mehr. Den Satz zum Schritt gibt es deshalb in `note` an.
const DONE: Tool = {
  name: "done",
  description: "End the task. Only call this when it is finished or cannot be done, for example because the user declined, never together with another tool and never to announce a next step. "
    + "If the task is about all of something, scroll through the whole list first. What you see is often only its beginning.",
  parameters: {
    type: "object", required: ["result"], additionalProperties: false,
    properties: { result: { type: "string", description: "The result for the user, in the language of the task" } },
  },
};
const NOTE = {
  type: "string",
  description: "In the language of the task, short: what you see and what you do next. "
    + "Also every fact you need later, for example the matches found so far, because older screenshots are removed.",
};
const RULE = "You can only reply with tool calls. Put the sentence that starts a reply into note. "
  + "Where these instructions say to reply without calling act, call done and put the reply into result.";

export class Gemini extends Chat {
  // Auch wenn man nach Pixeln fragt, antwortet Gemini in Tausendsteln.
  override readonly grid = 1000;
  // Google berechnet jedes Bild gleich, ein kleineres spart also nur etwas Zeit beim Hochladen. Mit 1280x720 zielte das
  // Modell in einem Formular aber bis zu 23 Pixel daneben (20 von 24 Treffern), damit traf es 24 von 24.
  override readonly picture = { max_pixels: 1920 * 1080, quality: 80 };

  constructor(key: string, more: Connection = {}) {
    super({
      name: "Gemini", key, base: "https://generativelanguage.googleapis.com/v1beta/openai", ...more, pictures_from_user: true,
      options: {
        // Ganz abschalten lässt sich das Nachdenken nicht, `minimal` kommt dem am nächsten.
        model: "gemini-3.5-flash-lite", reasoning_effort: "minimal", tool_choice: "required", stream_options: { include_usage: true },
      },
    });
  }

  override async next({ system, tools, turns }: Request, signal: AbortSignal): Promise<Reply> {
    const reply = await super.next({ system: `${system}\n\n${RULE}`, tools: [...tools.map(noted), DONE], turns }, signal);
    const said = new Set(reply.text ? [reply.text] : []);
    const calls = reply.calls.flatMap((call) => {
      if (call.name === DONE.name) return [];
      if (typeof call.args !== "object" || call.args === null) return [call];
      const { note, ...args } = call.args as Record<string, unknown>;
      if (typeof note === "string") said.add(note);
      return [{ ...call, args }];
    });
    const done = reply.calls.find(({ name }) => name === DONE.name);
    if (done && !calls.length) return { ...reply, calls, text: String((done.args as { result?: unknown } | undefined)?.result ?? "") };
    // Kommt noch etwas anderes, ist es nicht zu Ende. Ein Aufruf ohne Ergebnis darf nicht im Verlauf stehen.
    const raw = reply.raw as { tool_calls?: { function: { name: string } }[] };
    return { ...reply, calls, text: [...said].join(" "), raw: done ? { ...raw, tool_calls: raw.tool_calls?.filter((call) => call.function.name !== DONE.name) } : raw };
  }
}

function noted(tool: Tool): Tool {
  const parameters = tool.parameters as { properties: object; required: string[] };
  return { ...tool, parameters: { ...parameters, properties: { note: NOTE, ...parameters.properties }, required: ["note", ...parameters.required] } };
}
