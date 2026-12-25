// Any server with an OpenAI-compatible chat API, for example Ollama, vLLM or LM Studio on this computer.
import { Chat, type Connection } from "./chat.ts";

/** A local server may first have to load its model, and says nothing until then. */
const LOADING = 90_000;

export class Custom extends Chat {
  // Nothing is measured here, so it gets the size that suits most models.
  override readonly picture = { max_pixels: 1600 * 900, quality: 80 };

  /** Without a key no authorization header is sent. */
  constructor(url: string | undefined, model: string | undefined, key = "", more: Omit<Connection, "base"> = {}) {
    const base = address(url);
    if (!model?.trim()) throw new Error("STOOP_CUSTOM_MODEL is missing. Enter the name of the model for the custom provider.");
    super({
      // The host tells more than the word "custom" when the server is not running.
      name: new URL(base).host, key: key.trim(), base, silence_ms: LOADING, ...more, options: { model: model.trim() },
      // The API only allows pictures in messages of the user. Many servers refuse them anywhere else.
      pictures_from_user: true, usage_optional: true,
    });
  }
}

/** The base URL, also if someone pastes the whole address of the chat API. The control center checks the same. */
function address(url = ""): string {
  const base = url.trim().replace(/\/+$/, "").replace(/\/chat\/completions$/, "").replace(/\/+$/, "");
  if (!base) throw new Error("STOOP_CUSTOM_URL is missing. Enter the base URL of the custom provider, for example http://localhost:11434/v1.");
  // The URL itself is not repeated here, it could contain a password.
  if (!/^https?:\/\/[^\s/?#]+[^\s?#]*$/i.test(base) || !URL.canParse(base)) {
    throw new Error("STOOP_CUSTOM_URL is not a base URL. It must look like http://localhost:11434/v1 or https://example.com/v1.");
  }
  return base;
}
