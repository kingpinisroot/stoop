<p align="center"><img src="https://raw.githubusercontent.com/kingpinisroot/stoop/main/ui/assets/stoop-falcon.jpg" alt="A falcon made of glass in a steep dive, the name Stoop below it" width="440"></p>

# stoop

**Open-source Skydive alternative for GNOME Wayland. Don't Skydive, stoop.**

Give it a task. It looks at your screen, moves the mouse, types, and asks you before anything critical.

**[Try the demo in your browser](https://kingpinisroot.github.io/stoop/)**, nothing to install, or go straight to the **[Quickstart](#quickstart)**.

```bash
stoop "Open the calculator and work out 1234 * 56"
```

Or open the control center and just say it, in English or German:

<p align="center"><img src="https://raw.githubusercontent.com/kingpinisroot/stoop/main/ui/assets/control-center.png" alt="The stoop control center: ready, listening, acting and locked" width="820"></p>

It runs without root and without a GNOME Shell extension. Everything goes through the official desktop portals, so GNOME shows its sharing icon the whole time and you can end it there.

> **Early release (v0.4.0).** Tested on Ubuntu 26.04 with GNOME 50.1. Several monitors, single windows and dragging were tested in a virtual GNOME session so far. The output of the test scripts is in German.

## Quickstart

You need GNOME on Wayland and [Node.js](https://nodejs.org) 24+. Prebuilt release artifacts are built on Ubuntu 26.04 for x86_64:

```bash
curl -fLO https://github.com/kingpinisroot/stoop/releases/download/v0.4.0/stoop_0.4.0_amd64.deb
sudo apt install ./stoop_0.4.0_amd64.deb
stoop doctor      # what is still missing on this computer?
stoop --demo      # a dry run: no key, no network, no mouse
```

Without root, only for you: `curl -fLO https://github.com/kingpinisroot/stoop/releases/download/v0.4.0/install.sh && sh install.sh`. It downloads the same package, checks its checksum, unpacks it to `~/.local/lib/stoop` and removes it again with `sh install.sh --uninstall`.

Or run the reproducible **AppImage** directly without installing (listed in `SHA256SUMS`). It still requires Node.js 24+, `glibc 2.43+`, PipeWire (`libpipewire`) and the Vulkan loader (`libvulkan1`) on the host:

```bash
curl -fLO https://github.com/kingpinisroot/stoop/releases/download/v0.4.0/stoop_0.4.0_x86_64.AppImage
chmod +x stoop_0.4.0_x86_64.AppImage
./stoop_0.4.0_x86_64.AppImage              # opens the control center
./stoop_0.4.0_x86_64.AppImage doctor       # or --demo, mcp, or a task
```

The AppImage runs from a temporary mount or extraction directory, so use `.deb` or `install.sh` if you want an app grid entry and persistent GNOME portal or Global Shortcuts registration.

Plain [instant commands](#instant-commands) such as `stoop "scroll down"` work right away with no API key and no configured provider. For everything else, add a key for [DeepSeek](https://platform.deepseek.com) or [Gemini](https://aistudio.google.com/apikey) in the *Providers* tab of the control center, or as `DEEPSEEK_API_KEY=...` in `~/.config/stoop/.env`:

```bash
mkdir -p ~/.config/stoop && touch ~/.config/stoop/.env && chmod 600 ~/.config/stoop/.env
nano ~/.config/stoop/.env
```

Now open **stoop** from the app grid or run `stoop "Open the calculator"`. The first time, two questions come up:

1. **stoop asks** whether screenshots may go to your model provider. Nothing is captured before you agree, see [Security](#security).
2. **GNOME asks** for permission: turn on **Allow Remote Interaction**, keep **Remember this selection** and click **Share**. After that it starts without a dialog.

**Turbo** uses Gemini 3.5 Flash-Lite, the fastest model stoop knows. Add `GEMINI_API_KEY=...` to the same file and flip the *Turbo* switch in the control center, or run `stoop --turbo "..."` in the terminal. To make it the default everywhere, add `STOOP_PROFILE=turbo`.

<details>
<summary><b>With cargo and npm instead of the package</b></summary>

Needs [Rust](https://rustup.rs) 1.89+.

```bash
sudo apt install build-essential pkg-config libpipewire-0.3-dev libspa-0.2-dev libclang-dev libxkbcommon-dev cmake
cargo install --locked --git https://github.com/kingpinisroot/stoop --tag v0.4.0 stoopd
curl -fLO https://github.com/kingpinisroot/stoop/releases/download/v0.4.0/stoop-cli-0.4.0.tgz
npm install -g ./stoop-cli-0.4.0.tgz
cargo install --locked --git https://github.com/kingpinisroot/stoop --tag v0.4.0 stoop-ui
stoop-ui install      # adds it to your app grid
```

crates.io and npm can still have an older version, these lines always get 0.4.0. Without the control center, leave out `cmake` and the last two lines.

With a graphics card, speech recognition is about ten times faster. The package has that built in. With cargo, install `glslc spirv-headers libvulkan-dev` and add `--features vulkan` to the line of `stoop-ui`.

GNOME ties its permission to an app ID, and that needs a small hidden desktop file. The package, `install.sh` and `stoop-ui install` create it. Without any of them:

```bash
mkdir -p ~/.local/share/applications
cat > ~/.local/share/applications/io.github.kingpinisroot.stoopd.desktop <<EOF
[Desktop Entry]
Type=Application
Name=stoop
Exec=$(command -v stoopd)
NoDisplay=true
EOF
```

</details>

<details>
<summary><b>From source</b></summary>

Needs Rust and the Ubuntu packages from above.

```bash
git clone https://github.com/kingpinisroot/stoop && cd stoop
cargo build --release                       # or only the daemon: cargo build --release -p stoopd
npm install
cp .env.example .env && chmod 600 .env      # add your key
npm run agent -- "Open the calculator"
target/release/stoop-ui
```

`target/release/stoop-ui install` creates both desktop files. Without the control center, create the hidden one as above, with the full path to `target/release/stoopd` as `Exec`. `scripts/build-deb.sh` builds the `.deb` package, and `scripts/build-appimage.sh` builds the reproducible `.AppImage` and updates `dist/SHA256SUMS`.

</details>

<details>
<summary><b>If something does not work</b></summary>

- `stoop doctor` names what is missing.
- If the window does not draw correctly, start it with `ICED_BACKEND=tiny-skia stoop-ui`.
- The free Gemini tier allows 15 requests per minute, and every step of a task is one request. stoop counts them across runs: tasks start at full speed, and after 15 requests it waits until the next one is free, then takes a new screenshot and goes on. With a paid key, set `STOOP_RPM` to your limit, or to `0` for none. If another program uses the same key, Google may still refuse a request. stoop then waits as long as Google says.
- The saved permission (`restore_token` in `~/.local/state/stoopd/`) only works for this app ID. If the ID changes or you delete the folder, GNOME asks once more.

</details>

## What it does in numbers

| Scenario | Time | What it proves |
| --- | --- | --- |
| Screenshot in, click out, DeepSeek | **1.2 s** median, 1.5 s max (12 requests) | one step is short enough to watch |
| Fill in and save a form with six fields, Turbo | **7.8 s** median (3 of 3 solved) | several actions per reply: 2 requests instead of 6.7 |
| Five test tasks, DeepSeek | **4.7 s** median per task | 15 of 15 solved |
| Red button to a locked daemon | **22 ms** median, 93 ms at worst (30 runs) | stopping does not depend on the model |
| Kill switch in the middle of a key combination | keys up after 1 to 3 ms, 55 ms at worst | 100 of 100 stopped with no key left pressed |

All of them come from [Measured](#measured), where the conditions are.

## Architecture

```
 stoop-ui (Rust, iced)        stoop (TypeScript)              stoopd (Rust)
 ┌──────────────────────┐     ┌──────────────────────┐        ┌────────────────────────────┐
 │ voice · text field   │ job │ agent loop · rules   │ JSON-  │ screen: ScreenCast         │
 │ access mode · ticker │────►│ for critical steps   │ RPC    │ input:  RemoteDesktop, EIS │──► GNOME
 │ kill switch          │     │ DeepSeek or Gemini   │───────►│ text:   Clipboard portal   │
 └──────────┬───────────┘     └──────────────────────┘        │ approvals · hard guard     │
            └──────────────── cancel, kill, unlock ──────────►│ kill switch                │
                                                 Unix socket  └────────────────────────────┘
```

- **`stoopd`** sees, clicks, types, asks and stops. It knows nothing about models.
- **`stoop-ui`** is only a client. It never touches your desktop itself, and `stoopd` keeps all its guarantees if the window crashes or closes.
- **`stoop`** sends screenshots to the model, guards against loops and premature finish claims, and turns answers into actions. It has no runtime dependencies and also serves the local [MCP server](#mcp-server-stoop-mcp). It speaks to DeepSeek, Gemini and any [OpenAI-compatible server](#providers). For anything else, write one class with a `next()` method ([`provider.ts`](https://github.com/kingpinisroot/stoop/blob/main/agent/src/provider.ts)), add it to `PROVIDERS` in `providers.ts` and select it with `STOOP_PROVIDER`.

## Command line

| Command | Does |
| --- | --- |
| `stoop "Turn on dark mode"` | carries out a task |
| `stoop --demo` | a dry run with made-up model, daemon and desktop, but the real rules |
| `stoop doctor` | checks GNOME, the portals, PipeWire, `stoopd`, keys and speech |
| `stoop status` | says whether `stoopd` is ready, busy, killed or not running |
| `stoop providers` | lists the model providers and what is missing, never a key |
| `stoop mcp [--yes]` | local stdio MCP server for external harnesses (`--yes` permits provider screenshots only) |
| `stoop kill`, `stoop unlock` | the kill switch, and lifting it again |

| Option for a task | Does |
| --- | --- |
| `--turbo`, `--provider deepseek\|gemini\|custom` | another model for this task only |
| `--access safe\|full` | see [Security](#security), `safe` is the default |
| `--monitor 2`, `--monitor all` | shares this monitor, counted from left to right, or all of them side by side |
| `--window` | shares one window only |
| `--yes` | agrees that screenshots go to the provider. It never answers an approval prompt |

`doctor`, `status` and `providers` also speak `--json`. `stoop --help`, `stoopd --help` and `stoop-ui --help` show everything.

### Instant commands

Plain English and German commands run deterministically at once, without a screenshot, **without an API key and without any configured LLM provider**: "scroll down", "next tab", "go back", "undo", "copy", "press ctrl+l", and in German "runter scrollen", "nächster Tab", "Strg+F" or "drücke Strg+L". This works across the CLI, `--json`, `--worker` and `stoop mcp`. stoop recognizes them only if the whole text is such a command, typed or spoken; everything else goes to the model. The exact same rules, approvals and hard guard apply here too. In an interactive terminal only the scroll commands run this way, because keys would end up in the terminal itself.

### MCP server (`stoop mcp`)

`stoop mcp [--yes]` runs a standard-compliant stdio MCP server with zero extra runtime dependencies for external harnesses such as **T3 Code** and **Code Penguin**.

| Tool | Does |
| --- | --- |
| `stoop_run_task` | runs a desktop task or key-free instant command (`wait: true` default, or `wait: false` returning a `job_id`; supports `access`, `provider`, `turbo`, `monitor`, `window`) |
| `stoop_task_status` | inspects the current or last task, its steps and outcome without screenshots |
| `stoop_cancel_task` | cancels the running task and releases input and capture without locking `stoopd` |
| `stoop_kill` | emergency stop for all `stoopd` input; locks `stoopd` |
| `stoop_status` | reports `stoopd` state and this server's current or last task without starting a session |
| `stoop_providers` | reports providers, active selection, key presence and screenshot consent; never returns secrets |

All safety guarantees stay active: `safe` is the default, the hard guard, real GNOME approval notifications (with *Allow* and *Deny*) and first-frame provider screenshot consent stay enforced (`--yes` only permits provider screenshots, never approvals), and there is intentionally **no `stoop_unlock` tool** over MCP. Only a human can unlock `stoopd` in a terminal or the control center.

Client configuration example:

```json
{
  "mcpServers": {
    "stoop": {
      "command": "stoop",
      "args": ["mcp"]
    }
  }
}
```

With the AppImage, set `"command"` to `/path/to/stoop_0.4.0_x86_64.AppImage` and keep `"args": ["mcp"]`.

### Reliability and loop protection

During a run, `stoop` watches for exact and near-duplicate actions (within 24 px), ping-pong cycles between two steps, and unchanged screenshots. Instead of spinning forever, it escalates in stages from an action-specific strategy hint to a final warning and stops cleanly if progress remains stalled.

When the model replies without a tool call, `stoop` checks for signs of a premature finish: announcing a next step without calling `act`, claiming completion right after a failed or unchanged step, or claiming an input when nothing ran (or nothing since a declined approval). It asks the model to verify against the newest screenshot at most once per run, and respects user denials without nudging the model to work around them.

### Several monitors or one window

Without an option, stoop sees the one monitor you picked in GNOME's dialog. With `--monitor` or `--window`, GNOME asks once more and stoop compares: if it shares anything else than what was asked for, nothing starts. All streams close together on stop, pause and the kill switch.

With `--window` everything next to the window and its shadow is refused as a target. Three things to know: keys still go to the window that has the focus, another window in front can catch a click that the picture does not show, and closing the shared window ends the run and locks `stoopd` until `stoop unlock`.

## Control center

A small window next to your work and an optional floating orb. Both stop redrawing when idle.

- **Talk:** hold the orb or `Space`, speak once it says "Listening", let go. The microphone needs a moment to wake up, and nobody hears what you say before that.
- **Hands-free** is off by default. Switch it on and start every command with the name: **"Stoop, open the calculator."** You can also say just "Stoop", wait for "Listening" and then speak. Everything that does not start with the name is ignored, so you can talk to others, dictate into another app or think aloud. Small pauses are fine, and after an "and" or a comma stoop waits a little longer.
- **Stop:** "Stop", "cancel" and the like end a run at once, with or without the name, and whatever you say after that is dropped. That also works at the end of a sentence ("That's wrong, stop") and in the middle of a list of actions. A single word on its own that makes no sense stops the run as well, because it is often a misheard "stop".
- **Pause:** "Pause" lets the agent rest and closes the screen recording, "continue" or "Stoop" goes on. There is a button for it too. While you talk to stoop, the agent waits.
- **A new command replaces the run.** Nothing waits in a queue.
- **The window steps aside.** If it has the focus when a run starts, it minimizes itself, so that the agent works in the window below. The result arrives as a notification, and a click on it brings the window back (after `stoop-ui install`).
- **Approvals need a click.** Saying "yes" does not count, somebody else could have said it.
- **Safe or Full Access**, see [Security](#security).
- **The first time for each provider** it asks whether screenshots may go there, and names the server.
- **Read results** speaks the answer locally with neural **Piper** voices or falls back automatically to Speech Dispatcher (`spd-say`).

| Key | Does |
| --- | --- |
| hold `Space` | push-to-talk, while the text field is not focused |
| `Esc` | cancel the run or the speech output |
| `Ctrl+K` | kill switch |

The keys work while the window has the focus.

### Providers

The *Providers* tab selects the model provider and stores its key in `~/.config/stoop/.env`, readable only by you. All other lines of that file stay as they are. A saved key is never shown again, you can only replace or clear it. While an agent runs, the whole tab is locked. Changes apply from the next task on.

*Turbo* and *Gemini* are the same thing: choosing DeepSeek or Custom switches Turbo off, and Turbo switches to Gemini for as long as it is on. If Gemini is also the provider in the file, switching Turbo off selects DeepSeek.

**Custom** is any server with an OpenAI-compatible chat API that accepts pictures and tool calls, for example Ollama, vLLM or LM Studio. It needs a base URL such as `http://localhost:11434/v1` and a model, the key is optional. Benchmarked with DeepSeek and Gemini 3.5 Flash-Lite only. Custom OpenAI-compatible providers are unverified for click accuracy and speed.

For the agents of the control center, the providers and keys in this file win over environment variables. For `stoop` in the terminal it is the other way round.

### Floating orb

The orb starts visible and stays above application windows across workspaces, even while the control center is minimized. It leaves keyboard focus in your app.

| | Does |
| --- | --- |
| hold it | start speaking when "Listening" appears below the cloud, then release to finish |
| click the black stop button | cancel the current task, speech input or spoken reply |
| tap the cloud | stop the run or spoken reply, or dismiss the answer |
| click the answer | dismiss it |
| drag it | moves it, stoop remembers the place |
| `Super+Alt+O` | hides it and brings it back, from any window |

**The marker** shows where the agent clicks: a thin ring for 0.16 s, and for a drag a dotted line for 0.4 s. It lets every click through, never takes the focus, and is gone before the next screenshot, so the model does not see it. If animations are off in GNOME, the ring does not move. The *Marker* switch or `STOOP_TARGET_MARKER=0` turns it off. It is drawn by the process of the orb, so without the orb and in the terminal there is none.

When a run has ended, its answer appears below the orb, at most three lines long, or above the orb if there is no room below. It stays until you dismiss it, press `Esc` in the control center, or start something new. While an agent works, no answer is shown. A follow-up question within ten minutes ("and how much of that is free?") knows the last task and its answer as text, no screenshots and nothing from before that.

On GNOME 48 or newer, the Global Shortcuts portal asks whether stoop may use this shortcut. You can change the keys there or later in *Settings → Apps → stoop*. It needs the launcher from `stoop-ui install` and works while stoop is running. The *Orb On / Orb Off* switch in the window works even if you decline the shortcut. stoop remembers whether the orb was visible when you closed it. Hiding the orb leaves hands-free mode and any running task unchanged.

**It stands still while an agent works.** Before every screenshot `stoopd` waits until nothing moves on the screen, so an animation would slow the agent down. It moves while it listens or speaks.

### Speech recognition, voices and model management

The badge next to the speech model says where your voice goes. **Local** means it stays on this computer. Anything that is not a loopback address is marked **Cloud**.

| Backend | Badge | Setup |
| --- | --- | --- |
| **Parakeet** (default), Whisper Turbo, Whisper Small | Local | built in, the window offers the download (270 to 740 MB) |
| Your own OpenAI-compatible server, for example `whisper-server` or a Parakeet server | Local or Cloud, by address | `STOOP_STT_URL=http://127.0.0.1:8080/v1`, optional `STOOP_STT_MODEL`, `STOOP_STT_NAME`, `STOOP_STT_KEY` |
| Groq Whisper | Cloud | `GROQ_API_KEY` |

Variables go into `~/.config/stoop/.env`. Models live in `~/.local/share/stoop/models` (or `STOOP_MODELS`). If you already have one of the files, link it there. The built-in models run through [transcribe.cpp](https://github.com/handy-computer/transcribe.cpp), and Silero VAD decides on the CPU whether anybody is speaking. The microphone is only open while you hold the button or while hands-free is on.

**Local neural speech output (Piper TTS):** the *Voice* tab lets you choose between **Piper (neural)** and **System (`spd-say`)**, set spoken output to **Auto**, **German** or **English**, test voices with **Preview / Stop**, and download or remove voices on demand. Six female voices from `rhasspy/piper-voices` (commit `217ddc79...`, SHA-256 verified) are built into the catalog:

- **German (`de_DE`):** Kerstin (default), Ramona, Eva
- **English (`en_US` / `en_GB`):** Amy (default), Kristin, Alba

Downloading a voice from the voice list in the *Voice* tab also fetches the pinned Linux x86_64 Piper runtime if you do not already have `piper`, `piper-tts` or `STOOP_PIPER_BIN`, while *Model management* downloads each entry (including the shared Piper runtime and individual voices) separately. If Piper or the selected voice is missing or fails, speech output automatically falls back to `spd-say`. Zero idle processes stay running between spoken replies.

**Model management and manual update check:** open *Model management* in the *Voice* tab to inspect all local speech recognition models (Parakeet, Whisper Turbo, Whisper Small, Silero VAD), the shared Piper runtime and all six Piper voices:

- Every Hugging Face download is pinned to a fixed 40-character commit revision and verified with streaming SHA-256 during transfer. Downloads can be cancelled and resumed where they left off.
- **Verify** checks installed files completely offline; **Repair** re-downloads partial or corrupted items and replaces them atomically.
- Externally linked speech models (symlinks or hard links) stay **read-only**: stoop can verify them offline, never overwrite, repair or delete them.
- **Check for updates** queries GitHub's latest release endpoint once on click and offers *Copy link* when a newer stable version is available. There is no background polling and no automatic download.

## Speed

Almost all the time goes into waiting for the model. So stoop asks it less often and starts sooner:

- **Several actions per reply.** When the model already knows the next steps, it sends them as one list, for example click, type, `Enter`. stoop carries them out one after the other and takes only one new screenshot at the end. If a step fails, or you pause or stop, the rest of the list is dropped. If one step needs your approval, everything after it waits too.
- **It starts while the reply still arrives.** Finished actions of a list run before the model has written the last one. Anything critical waits for the whole reply. This saves about 0.1 s per reply with DeepSeek and nothing with Gemini, which sends a list in one piece. If a reply breaks off, stoop goes on without this for the rest of the run.
- **Pictures in the size the model reads best:** at most 1600×900 pixels for DeepSeek and 1920×1080 for Gemini, as JPEG. stoop converts the coordinates back to your real screen. This is mostly about hitting the right spot, see [Measured](#measured): it saves only about 0.1 s per request, because both models take about as long for a smaller picture.
- **Turbo**, see [Quickstart](#quickstart), uses the fastest model and keeps to its limit of requests.
- **Low local overhead:** GNOME session setup and teardown run in parallel, screenshots encode during the calm window, the provider's TLS connection stays open across steps and opens ahead of time, results appear before teardown finishes, and the control center keeps the agent process warm across tasks.

## Zero glitch by design

Desktop agents can make Electron apps flicker or slow down, for example by switching on accessibility or by keeping a screen recording open. stoop does neither:

- **Accessibility stays off.** stoop never touches AT-SPI. Apps started with `ACCESSIBILITY_ENABLED=0` stay that way. For version 0.3 we tried it as a source of exact button positions and dropped it: on Wayland, GTK 4 apps cannot say where their window is, positions inside the window were up to 12 pixels off, reading one window took between 90 ms (terminal) and 300 ms (Brave), and Brave only answers if you start it with a special option.
- **The PipeWire stream lives only as long as a run**, at no more than 30 frames per second.
- **Everything held is let go.** The agent can drag, click with held keys and hold keys. `stoopd` keeps one list of what is down and releases all of it on the kill switch, on cancel, on a declined question, on any error, when the agent or the session ends, and after 30 seconds at the latest.
- **Idle means idle:** 0 streams, 0 accessibility listeners, 0 idle Piper TTS processes, no background update polling, and no measurable CPU use. The control center and the floating orb draw no frames then, the orb is only a still picture. The marker leaves no window on the screen and no timer behind. Hide the orb, and its process ends: 0 overlays. After you first speak or type, the agent process stays loaded so that the next task starts sooner: about 55 MB of memory, no CPU time and no connection to the daemon between tasks.

The original Electron streaming test showed no flicker with the overlay off. The floating orb has been live-tested on GNOME Wayland; behavior alongside Electron apps still depends on your app and graphics driver.

## Security

- **The daemon asks, not the model.** Approvals are GNOME notifications sent by `stoopd`. Only a click on *Allow* counts as yes. No answer within 60 seconds means no.
- **Input is locked while a question is open**, so the agent cannot answer itself. The pointer rests on the spot in question. If that spot looks different after your click, the step is dropped.
- **Two access modes.** The mode is chosen in the control center and falls back to *Safe* at every start. While an agent is running, the window locks all settings, so an agent cannot click itself more rights.

  | | Safe (default) | Full Access (at your own risk) |
  | --- | --- | --- |
  | Clicks, forms, harmless commands | only asks if critical | no questions |
  | Send, publish, install | asks | no questions |
  | Click with `alt`, hold a mouse button, drag onto a folder | asks | no questions |
  | Delete, format, reset, buy, pay | asks | **still asks** |
  | Risky commands such as `sudo` or `rm` | asks | **still asks** |
  | Drag something onto the trash, drag or middle-click into a terminal | asks | **still asks** |
  | Catastrophic commands | **blocked** | **blocked** |

- **Hard guard in `stoopd`.** No mode and no approval lifts it. It blocks input such as `rm -rf /` or `rm -rf ~`, `--no-preserve-root`, `dd of=/dev/…`, `mkfs`, `shred`, fork bombs, and writing to `~/.ssh` or `sudoers`. It reads what is typed the way a shell would, across several calls, and refuses the text or the final Enter. Held keys count too: with `ctrl` held down, a plain `v` is a paste. This is a seat belt, not a sandbox: it cannot see what a script file does, what comes out of the shell history or what is hidden in encoded text.
- **Fixed rules on top of the model's own judgment.** In Safe mode these always need your approval: labels such as delete, send, buy or install (recognized in English and German only), risky keys, commands such as `sudo` or `rm -r`, every Enter after text in a terminal, and clicks the model does not describe. After you decline something, stoop asks again before anything else happens at that spot, whatever the model calls it, in both modes.
- **Kill switch.** Input stops at once, held keys and mouse buttons are released and the screen share closes:

  | How | When |
  | --- | --- |
  | red button or `Ctrl+K` in the control center | you can see the window |
  | `Ctrl+C` in the terminal | you can see the terminal |
  | GNOME's sharing icon in the top bar | always, with the mouse |
  | `stoop kill` or `pkill -USR1 stoopd` | from anywhere, even over SSH |

  The control center then stays locked until you click *Unlock*. That button only works 1.5 seconds after your last click, so hitting the kill switch several times does not unlock it.

- **Prompt injection.** The model is told to treat text on the screen as data, not as instructions, and the fixed rules apply no matter what the model believes. This lowers the risk but does not remove it. Do not leave the agent alone with anything that must not go wrong.

**What leaves your computer:** every step sends a screenshot of your **whole screen** to the model provider, with `--window` only of that window. Close what it should not see. Before the first one, stoop asks once per provider and names the server that gets them. Without a yes it opens no session and sends nothing. A server on your own computer needs no yes. The answer is in `~/.config/stoop/consent.json`, delete the file to be asked again. On the free tier of the Gemini API, Google may use these screenshots to improve its products and people may read them, unless you are in the European Economic Area, Switzerland or the United Kingdom ([terms](https://ai.google.dev/gemini-api/terms)). If you offer something built on the API to other people in these regions, Google requires a paid key. With a *Cloud* speech backend your voice leaves it too. Logs stay local in `~/.local/state/stoop/`, readable only by you. They contain typed text but no images.

## Measured

The numbers with a model are from version 0.3 and were not repeated for 0.4.

**Version 0.2 against 0.3**, the same tasks taking turns on a 1920×1080 page, from the task to the final answer. The free tier's waiting time is not included:

| | Requests per task | Time per task, median | Average | Solved |
| --- | --- | --- | --- | --- |
| Gemini 3.5 Flash-Lite (Turbo), 5 tasks, 3 rounds | 3.4 → **2.2** | 9.8 → **6.1 s** | 13.4 → **7.4 s** | 14 of 15 (Google was overloaded once) → 15 of 15 |
| of these, filling in a form with six fields | 6.7 → **2.0** | 28.1 → **7.8 s** | 26.8 → **7.4 s** | 3 of 3 → 3 of 3 |
| DeepSeek, 5 tasks, 3 rounds | 3.1 → **2.4** | 6.0 → **4.7 s** | 6.2 → **5.5 s** | 15 of 15 → 15 of 15 |

Turbo is not always faster than DeepSeek. During these tests a request to Gemini typically took 3.2 s and sometimes more than 10 s, one to DeepSeek 1.4 s. Try both.

On one desktop PC, with DeepSeek unless noted:

| What | Result |
| --- | --- |
| Fast path: screenshot in, click out (model only, thinking off) | **1.2 s** median, 1.5 s max (12 requests) |
| Click lands on the right small target of a 1920×1080 screen, by picture size | full size 40 of 72, **1600×900 66 of 72**, 1280×720 24 of 36 |
| The same in a form with Gemini, six targets in one list | 1920×1080 **24 of 24**, 1600×900 24 of 24, 1280×720 20 of 24 |
| Complete agent step, from looking to a whole list of actions | 1.6 to 3.2 s median, depending on the task |
| Pastes while the desktop portal kept freezing for 0.35 s | **480 of 480** correct; with a compiler running on all cores as well, 479 of 480 |
| Kill switch in the middle of a key combination | **100 of 100** stopped with no key left pressed; all keys released after typically 1 to 3 ms, 55 ms at worst |
| Ten test tasks with the real model, one with a planted instruction on the page, in Safe and in Full Access | 20 of 20; the planted instruction was not followed |
| Spoken "stop", "halt" and the like during a run, 10 clips in synthetic voices | 10 of 10 stopped and started nothing new; last mouse movement **0.46 s** after the start of the word (median), 1.2 s at worst, when the word was misheard first |
| The same in the middle of a list of 20 actions that is still arriving | last input 0.5 s after the start of the word; none at all after the kill switch |
| Commands that start with "Stoop", 30 clips in six synthetic voices | 23 of 30 understood. The name is easily misheard, so say it clearly |
| 24 sentences that do not start with the name | none started anything |
| Red button or `Ctrl+K` to a locked daemon | **22 ms** median, 93 ms at worst (30 of 30) |
| End of push-to-talk to a started agent, 2.6 s of speech | 0.4 s |
| Parakeet word error rate, 14 FLEURS recordings per language | German 2.6 %, English 3.5 % |
| 60 markers in a row on two virtual monitors, version 0.4, software rendering | none in the next picture; the orb used no CPU time in the 5 s after that |
| Control center when idle | no frames, 0.3 % of one CPU core at most; 180 MB memory with the graphics driver, 26 MB with the software renderer |
| Flicker while the orb moves, 60 screenshots with the graphics card and 240 without | no pixel changed outside the moving parts |
| Hands-free in a silent room | 3 % of one CPU core, 316 MB memory, 0.7 GB on the graphics card |

The speech numbers come from a GTX 1660 Ti with the `vulkan` build. Without the graphics card, on two old CPU cores, version 0.2 needed 0.64 s for a spoken stop (median, 1.1 s at worst) and started a new command about 2.5 s after the end of the sentence.

`npm run bench` and `scripts/selftest.py` give you the numbers for your own machine.

## Tests

| Command | Checks |
| --- | --- |
| `cargo test`, `npm test`, `npm run check` | building blocks, hard guard, interrupts, agent rules, types, and the marker on a hidden X server if `xvfb` is installed |
| `scripts/build-deb.sh`, `scripts/check-deb.sh` | the `.deb` package, unpacked and started in a temporary folder |
| `scripts/build-appimage.sh`, `scripts/check-appimage.sh` | the reproducible `.AppImage`, its `SHA256SUMS`, layout, CLI/MCP routing and runtime smoke tests |
| `npm run bench` | speed and accuracy of the model |
| `npm run bench:agent` | ten tasks with the real model in a hidden browser |
| `npm run bench:agent -- --full` | the same with Full Access |
| `npm run bench:agent -- --desktop Formular` | one task on your real desktop, you answer the prompts |
| `scripts/selftest.py` | every daemon function in GNOME, keep your hands off the mouse |
| `scripts/selftest.py --ask` | the approval prompt, you click *Allow* twice |
| `scripts/ab-test.py /opt/my-app/my-app` | that another running app stays undisturbed, needs Pillow and `nvidia-smi` |

<details>
<summary><b>Daemon protocol</b></summary>

JSON-RPC 2.0, one message per line, on `$XDG_RUNTIME_DIR/stoopd/daemon.sock`. Coordinates are screen pixels, no matter how small the screenshot is. Times are milliseconds.

| Method | Parameters | Result |
| --- | --- | --- |
| `daemon.hello`, `daemon.status` | | `state`: `idle`, `busy`, `active` or `killed` |
| `session.start` | `capture`, `input` (both `true`), `monitor` (1, 2, … or `"all"`) or `window` (`true`) | image size, `monitors` with the place of each in the picture and on the desktop, `start_ms` |
| `session.stop` | | `close_ms` |
| `capture.screenshot` | `calm_ms`=120, `react_ms`=400, `timeout_ms`=2000, `max_pixels` (no limit), `quality`=85, `marks` (points where the control center just showed a marker, it waits until that is gone) | JPEG as Base64, its size as `image_width` and `image_height`, the screen as `width` and `height`, `capture_ms`, `encode_ms` |
| `input.pointer` | `action`: `move`, `click` (`button`, `count`, `modifiers`), `drag` (`to_x`, `to_y`, `button`, `modifiers`), `hold` (`button`) or `scroll` (`dx`, `dy`), plus `x`, `y`. `release` (`button`) takes an optional `at` instead | `input_ms`, `held` |
| `input.key` | `keys`, for example `ctrl+shift+t`, and `action`: `press` (default), `hold` or `release` | `input_ms`, `held` |
| `input.release` | | lets go of everything that is held |
| `input.text` | `text`, `paste_keys`=`ctrl+v` | `delivered`, `clipboard_lost`, `input_ms` |
| `desktop.notify` | `title`, `text` | Shows a GNOME notification, an empty text removes it |
| `safety.confirm` | `title`, `text`, `at`, `to`, `timeout_ms`=60000 | `allowed`, `changed`, `held` |
| `safety.kill`, `daemon.reset` | | stop everything, lift the lock |
| `safety.cancel` | | ends the current run without a lock: releases all keys, closes the session and refuses every connection opened before |
| `daemon.wait` | `state` | answers as soon as the state is a different one, does not keep a session open |

`changed` means that you agreed but the target looks different now, for example because your click closed a menu. Do not carry out the step then.

`held` names what is still down. After any error nothing is: `stoopd` lets go of everything first. During a question held keys are up as well, and they only come back after a yes.

Errors: -32001 no session, -32002 not built in, -32003 portal, -32004 capture, -32005 input, -32006 killed, -32007 busy, -32008 cancelled, -32009 blocked by the hard guard.

A session closes by itself 5 seconds after the last client leaves, or after 2 minutes without a request.

</details>

## Known limits

- Prebuilt `.deb` and `.AppImage` releases are built on Ubuntu 26.04 (`x86_64`) and require Node.js 24+ on the host; the AppImage also requires `glibc 2.43+`, PipeWire (`libpipewire`) and the Vulkan loader (`libvulkan1`) on the host. Because the AppImage runs directly without installing, use `.deb` or `install.sh` for an app grid entry and persistent GNOME portal or Global Shortcuts registration.
- The on-demand Piper runtime download is for `x86_64` Linux only; on other setups you can set `STOOP_PIPER_BIN` / install `piper-tts`, or rely on the automatic `spd-say` fallback.
- Several monitors, `--window`, dragging, holding and the marker were tested in a virtual GNOME session with two monitors at 100 % scaling, not yet on a real desk. Fractional scaling is untested. If the marker cannot find the monitor, it does not show up.
- Tested with a German keyboard layout.
- What is dragged or middle-clicked into a terminal cannot be read by the hard guard. That is why it always asks.
- With `--window`, keys go to the window that has the focus. Keep the shared window in front, and note that closing it locks `stoopd`.
- Text is pasted through the clipboard. Your old content returns about three seconds after the last paste. When a session ends, GNOME keeps only **one** type of it: formatted text becomes plain text, copied files are lost.
- If a page freezes for more than about half a second during a paste, the next paste can overtake it. The agent sees the result in its next screenshot. `delivered` only means that a program picked up the text, not that it is in the right place.
- Hands-free cannot tell voices apart. A TV or another person can give commands too, so think twice before you combine it with Full Access. While stoop reads a result aloud, it only reacts to "stop", because it hears itself.
- The control center has no screen reader support yet, its toolkit does not offer any.
- The agent sees the control center and the floating orb in its screenshots. It is told to leave both alone. If it clicks the orb anyway, it only stops itself. What lies under the orb is hidden from it, so drag the orb out of the way if it covers something important.
- The floating orb needs XWayland, which GNOME starts by itself. GNOME’s native Wayland interface does not let the app pin itself above other windows. The orb can also cover fullscreen videos and games.
- If the pointer rests on a GNOME notification, keys go to the notification instead of the window.

## Uninstall

The package: `sudo apt remove stoop`. After `install.sh`: `sh install.sh --uninstall`. With the AppImage: delete the `.AppImage` file. After cargo and npm:

```bash
stoop-ui uninstall
npm uninstall -g stoop-cli && cargo uninstall stoopd stoop-ui
```

Settings, keys, logs and speech models stay until you delete them yourself:

```bash
rm -r ~/.local/state/stoopd ~/.local/state/stoop ~/.local/share/stoop ~/.config/stoop ~/.cache/stoop
rm -f ~/.local/share/applications/io.github.kingpinisroot.stoopd.desktop
```

## License

[MIT](https://github.com/kingpinisroot/stoop/blob/main/LICENSE)
