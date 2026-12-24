// DeepSeek im gemessenen Fast Path: ohne Thinking.
import { Chat, type Connection } from "./chat.ts";

export class DeepSeek extends Chat {
  // Mit 1920x1080 traf das Modell 20 von 36 kleinen Zielen, mit 1600x900 31 und mit 1280x720 nur 24.
  override readonly picture = { max_pixels: 1600 * 900, quality: 80 };

  constructor(key: string, more: Connection = {}) {
    super({ name: "DeepSeek", key, base: "https://api.deepseek.com", ...more, options: { model: "deepseek-flash", thinking: { type: "disabled" } } });
  }
}
