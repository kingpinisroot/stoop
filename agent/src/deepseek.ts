// DeepSeek in the measured fast path: without thinking.
import { Chat, type Connection } from "./chat.ts";

export class DeepSeek extends Chat {
  // With 1920x1080 the model hit 20 of 36 small targets, with 1600x900 31, and with 1280x720 only 24.
  override readonly picture = { max_pixels: 1600 * 900, quality: 80 };

  constructor(key: string, more: Connection = {}) {
    super({ name: "DeepSeek", key, base: "https://api.deepseek.com", ...more, options: { model: "deepseek-flash", thinking: { type: "disabled" } } });
  }
}
