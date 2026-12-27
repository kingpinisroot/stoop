// Gemini through Google's OpenAI-compatible interface.
import { Chat, type Connection } from "./chat.ts";
import type { Reply, Request, Tool } from "./provider.ts";

const RESULT = "The result for the user, in the language of the task and as short as it can be and still be true. "
  + "For a question only the answer itself, for example \"6.4 GiB of 16 GiB free\", without how you found it. Say it if something did not work or is missing.";

// Without the requirement to call a tool, the model often only announces what it wants to do, and that would
// look like the result. With it, it writes no more text. That is why the sentence about the step goes into `note`.
const DONE: Tool = {
  name: "done",
  description: "End the task. Only call this when it is finished or cannot be done, for example because the user declined, never together with another tool and never to announce a next step. "
    + "If the task is about all of something, scroll through the whole list first. What you see is often only its beginning.",
  parameters: {
    type: "object", required: ["result"], additionalProperties: false,
    properties: { result: { type: "string", description: RESULT } },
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
  // Even when you ask for pixels, Gemini answers in thousandths.
  override readonly grid = 1000;
  // Google charges the same for every picture, so a smaller one only saves some upload time. With 1280x720 the
  // model aimed up to 23 pixels off in a form (20 of 24 hits), with this it hit 24 of 24.
  override readonly picture = { max_pixels: 1920 * 1080, quality: 80 };

  constructor(key: string, more: Connection = {}) {
    super({
      name: "Gemini", key, base: "https://generativelanguage.googleapis.com/v1beta/openai", ...more, pictures_from_user: true,
      options: {
        // Thinking cannot be switched off completely, `minimal` comes closest.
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
    if (done && !calls.length) {
      const text = String((done.args as { result?: unknown } | undefined)?.result ?? "");
      // If the run goes on after all, a call without a result must not stay in the history. So it goes back as plain text.
      return { ...reply, calls, text, raw: { role: "assistant", content: text } };
    }
    // If anything else arrives, it is not finished. A call without a result must not stay in the history.
    const raw = reply.raw as { tool_calls?: { function: { name: string } }[] };
    return { ...reply, calls, text: [...said].join(" "), raw: done ? { ...raw, tool_calls: raw.tool_calls?.filter((call) => call.function.name !== DONE.name) } : raw };
  }
}

function noted(tool: Tool): Tool {
  const parameters = tool.parameters as { properties: object; required: string[] };
  return { ...tool, parameters: { ...parameters, properties: { note: NOTE, ...parameters.properties }, required: ["note", ...parameters.required] } };
}
