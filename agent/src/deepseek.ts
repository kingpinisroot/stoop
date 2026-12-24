// DeepSeek im gemessenen Fast Path: ohne Thinking.
import { Chat } from "./chat.ts";

export class DeepSeek extends Chat {
  constructor(key: string, base = "https://api.deepseek.com", silence_ms?: number) {
    super({ name: "DeepSeek", key, base, silence_ms, options: { model: "deepseek-flash", thinking: { type: "disabled" } } });
  }
}
