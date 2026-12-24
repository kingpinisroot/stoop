// A browser with a throwaway profile, controlled through DevTools.
import { spawn } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";

export type Page = { cdp: (method: string, params?: object) => Promise<any>; js: (expression: string) => Promise<any> };

/** Without `visible` it draws invisibly and exactly as large as given. */
export async function openBrowser({ visible = false, width = 1600, height = 900 } = {}) {
  const profile = mkdtempSync(join(tmpdir(), "stoop-browser-"));
  const flags = visible ? ["--start-maximized"] : ["--headless=new", "--disable-gpu"];
  const browser = spawn(process.env.BROWSER_BIN ?? "brave-browser", [
    ...flags, "--no-first-run", "--no-default-browser-check", "--password-store=basic", "--remote-debugging-port=0", `--user-data-dir=${profile}`, "about:blank",
  ], { stdio: "ignore", detached: true });

  const close = async () => {
    if (browser.pid) try { process.kill(-browser.pid); } catch {}
    await sleep(300);
    rmSync(profile, { recursive: true, force: true, maxRetries: 5 });
  };
  try {
    const file = join(profile, "DevToolsActivePort");
    for (let i = 0; !existsSync(file) || !readFileSync(file, "utf8"); i++) {
      if (i > 200) throw new Error("Browser hat keinen DevTools-Port geöffnet");
      await sleep(100);
    }
    const [port, path] = readFileSync(file, "utf8").split("\n");
    const boss = await connect(`ws://127.0.0.1:${port}${path}`);

    /** Every page gets its own window, otherwise the browser only draws the frontmost one. */
    const open = async (url: string): Promise<Page> => {
      const { targetId } = await boss("Target.createTarget", { url: "about:blank", newWindow: true });
      const cdp = await connect(`ws://127.0.0.1:${port}/devtools/page/${targetId}`);
      const js = async (expression: string) => {
        const { result, exceptionDetails } = await cdp("Runtime.evaluate", { expression, returnByValue: true, awaitPromise: true });
        if (exceptionDetails) throw new Error(exceptionDetails.exception?.description ?? exceptionDetails.text);
        return result.value;
      };
      if (!visible) await cdp("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile: false });
      await cdp("Page.navigate", { url });
      await js(`new Promise((ok) => document.readyState === "complete" ? ok() : addEventListener("load", () => ok()))
        .then(() => document.fonts.ready).then(() => new Promise((ok) => setTimeout(ok, 100)))`);
      return { cdp, js };
    };
    return { open, close };
  } catch (error) {
    await close();
    throw error;
  }
}

async function connect(url: string): Promise<Page["cdp"]> {
  const socket = new WebSocket(url);
  await new Promise((ok, fail) => { socket.onopen = ok; socket.onerror = () => fail(new Error("DevTools nicht erreichbar")); });
  const waiting = new Map<number, (message: any) => void>();
  socket.onmessage = ({ data }) => {
    const message = JSON.parse(String(data));
    waiting.get(message.id)?.(message);
    waiting.delete(message.id);
  };
  let last = 0;
  return (method, params = {}) => new Promise((ok, fail) => {
    waiting.set(++last, ({ error, result }) => (error ? fail(new Error(`${method}: ${error.message}`)) : ok(result)));
    socket.send(JSON.stringify({ id: last, method, params }));
  });
}
