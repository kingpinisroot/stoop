// Generates screen.* and dialog.* (jpg, png) and targets.json from testpage.html.
// Runs before every npm run bench. The files are not in the repo.
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { openBrowser } from "./browser.ts";

const dir = import.meta.dirname;
const { open, close } = await openBrowser();
try {
  const targets: object[] = [];
  for (const [name, hash] of [["screen", ""], ["dialog", "#dialog"]]) {
    const { cdp, js } = await open(`file://${join(dir, "testpage.html")}${hash}`);
    const found = await js("measure()");
    if (found.some((t: any) => !t.w || !t.h)) throw new Error(`Ziel ohne Fläche in ${name}`);
    targets.push(...found.map((t: object) => ({ image: name, ...t })));
    for (const [ext, options] of [["png", { format: "png" }], ["jpg", { format: "jpeg", quality: 85 }]] as const) {
      writeFileSync(join(dir, `${name}.${ext}`), Buffer.from((await cdp("Page.captureScreenshot", options)).data, "base64"));
    }
  }
  writeFileSync(join(dir, "targets.json"), JSON.stringify({ width: 1600, height: 900, targets }, null, 1) + "\n");
} finally {
  await close();
}
