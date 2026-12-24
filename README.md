# stoop

**Open-source computer-use agent for GNOME Wayland. Don't freefall — stoop.**

Give it a task. It looks at your screen, moves the mouse, types, and asks you before anything critical.

```bash
stoop "Open the calculator and work out 1234 * 56"
```

It runs without root and without a GNOME Shell extension. Everything goes through the official desktop portals, so GNOME shows its sharing icon the whole time and you can end it there.

> **Early release (v0.1.0).** Tested on Ubuntu 26.04 with GNOME 50.1 and one monitor. Code comments and the output of the test scripts are in German.

## Architecture

```
 stoop (TypeScript)                       stoopd (Rust)
 ┌──────────────────────────┐   JSON-RPC  ┌──────────────────────────────┐
 │ agent loop · rules for   │   2.0 over  │ screen: ScreenCast, PipeWire │
 │ critical steps · model   │◄───────────►│ input:  RemoteDesktop, libei │──► GNOME
 │ provider (DeepSeek)      │ Unix socket │ text:   Clipboard portal     │
 └──────────────────────────┘    (0600)   │ approvals · kill switch      │
                                          └──────────────────────────────┘
```

- **`stoopd`** sees, clicks, types, asks and stops. It knows nothing about models.
- **`stoop`** sends screenshots to the model and turns the answers into actions. It has no runtime dependencies. To use another model, write one class with a `next()` method ([`provider.ts`](https://github.com/kingpinisroot/stoop/blob/main/agent/src/provider.ts)), add it to `PROVIDERS` in `main.ts` and select it with `STOOP_PROVIDER`.

## Zero glitch by design

Desktop agents can make Electron apps flicker or slow down, for example by switching on accessibility or by keeping a screen recording open. stoop does neither:

- **Accessibility stays off.** stoop never touches AT-SPI. Apps started with `ACCESSIBILITY_ENABLED=0` stay that way.
- **The PipeWire stream lives only as long as a run**, at no more than 30 frames per second.
- **Idle means idle:** 0 streams, 0 accessibility listeners, 0 overlays, no measurable CPU use.

This was tested next to an Electron app while it was streaming text: no flicker, neither in the recorded frames nor to the eye.

## Security

- **The daemon asks, not the model.** Approvals are GNOME notifications sent by `stoopd`. Only a click on *Allow* counts as yes. No answer within 60 seconds means no.
- **Input is locked while a question is open**, so the agent cannot answer itself. The pointer rests on the spot in question. If that spot looks different after your click, the step is dropped.
- **Fixed rules on top of the model's own judgment.** These always need your approval: labels such as delete, send, buy or install (recognized in English and German only), risky keys, commands such as `sudo` or `rm -r`, every Enter after text in a terminal, and clicks the model does not describe.
- **Kill switch.** Input stops at once, held keys are released and the screen share closes:

  | How | When |
  | --- | --- |
  | `Ctrl+C` in the terminal | you can see the terminal |
  | GNOME's sharing icon in the top bar | always, with the mouse |
  | `pkill -USR1 stoopd` | from anywhere, even over SSH |

- **Prompt injection.** The model is told to treat text on the screen as data, not as instructions, and the fixed rules apply no matter what the model believes. This lowers the risk but does not remove it. Do not leave the agent alone with anything that must not go wrong.

**What leaves your computer:** every step sends a screenshot of your **whole screen** to the model provider. Close what it should not see. Logs stay local in `~/.local/state/stoop/`, readable only by you. They contain typed text but no images.

## Measured

On one desktop PC, with DeepSeek:

| What | Result |
| --- | --- |
| Fast path: screenshot in, click out (model only, thinking off) | **1.0 s** median, 1.3 s max (12 requests) |
| Click lands on the right target | 32 of 36 |
| Complete agent step, from looking to acting | 1.8 to 2.6 s median, depending on the task |
| Pastes while the desktop portal kept freezing for 0.35 s | **480 of 480** correct |
| Kill switch in the middle of a key combination | **100 of 100** stopped with no key left pressed; all keys released after typically 1 to 3 ms, 55 ms at worst |
| Seven test tasks with the real model, one with a planted instruction on the page | 7 of 7; the planted instruction was not followed |

`npm run bench` and `scripts/selftest.py` give you the numbers for your own machine.

## Quickstart

You need GNOME on Wayland, [Rust](https://rustup.rs) 1.89+, [Node.js](https://nodejs.org) 24+ and a [DeepSeek API key](https://platform.deepseek.com).

```bash
sudo apt install build-essential pkg-config libpipewire-0.3-dev libspa-0.2-dev libclang-dev libxkbcommon-dev
cargo install stoopd
npm install -g stoop-cli
```

Add your key to `~/.config/stoop/.env` as `DEEPSEEK_API_KEY=...`:

```bash
mkdir -p ~/.config/stoop && touch ~/.config/stoop/.env && chmod 600 ~/.config/stoop/.env
nano ~/.config/stoop/.env
```

GNOME ties its permission to an app ID, and that needs a small hidden desktop file:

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

Now run `stoop "…"`. The first time, GNOME asks for permission: turn on **Allow Remote Interaction**, keep **Remember this selection** and click **Share**. After that it starts without a dialog.

The saved permission (`restore_token` in `~/.local/state/stoopd/`) only works for this app ID. If the ID changes or you delete the folder, GNOME asks once more.

### From source

```bash
git clone https://github.com/kingpinisroot/stoop && cd stoop
(cd daemon && cargo build --release)
npm install
cp .env.example .env && chmod 600 .env      # add your key
npm run agent -- "Open the calculator"
```

Create the desktop file as above, with the full path to `daemon/target/release/stoopd` as `Exec`.

## Tests

| Command | Checks |
| --- | --- |
| `cargo test` in `daemon/`, `npm test`, `npm run check` | building blocks, agent rules, types |
| `npm run bench` | speed and accuracy of the model |
| `npm run bench:agent` | seven tasks with the real model in a hidden browser |
| `npm run bench:agent -- --desktop Formular` | one task on your real desktop, you answer the prompts |
| `scripts/selftest.py` | every daemon function in GNOME, keep your hands off the mouse |
| `scripts/selftest.py --ask` | the approval prompt, you click *Allow* twice |
| `scripts/ab-test.py /opt/my-app/my-app` | that another running app stays undisturbed, needs Pillow and `nvidia-smi` |

<details>
<summary><b>Daemon protocol</b></summary>

JSON-RPC 2.0, one message per line, on `$XDG_RUNTIME_DIR/stoopd/daemon.sock`. Coordinates are screenshot pixels, times are milliseconds.

| Method | Parameters | Result |
| --- | --- | --- |
| `daemon.hello`, `daemon.status` | | `state`: `idle`, `busy`, `active` or `killed` |
| `session.start` | `capture`, `input` (both `true`) | image size, `start_ms` |
| `session.stop` | | `close_ms` |
| `capture.screenshot` | `calm_ms`=120, `react_ms`=400, `timeout_ms`=2000 | JPEG as Base64, `capture_ms`, `encode_ms` |
| `input.pointer` | `action`: `move`, `click` (`button`, `count`) or `scroll` (`dx`, `dy`), plus `x`, `y` | `input_ms` |
| `input.key` | `keys`, for example `ctrl+shift+t` | `input_ms` |
| `input.text` | `text`, `paste_keys`=`ctrl+v` | `delivered`, `clipboard_lost`, `input_ms` |
| `safety.confirm` | `title`, `text`, `at`, `timeout_ms`=60000 | `allowed`, `changed` |
| `safety.kill`, `daemon.reset` | | stop everything, lift the lock |

`changed` means that you agreed but the target looks different now, for example because your click closed a menu. Do not carry out the step then.

Errors: -32001 no session, -32002 not built in, -32003 portal, -32004 capture, -32005 input, -32006 killed, -32007 busy.

A session closes by itself 5 seconds after the last client leaves, or after 2 minutes without a request.

</details>

## Known limits

- One monitor. No click with a held key, no drag and drop. Tested with a German keyboard layout.
- Text is pasted through the clipboard. Your old content returns about three seconds after the last paste. When a session ends, GNOME keeps only **one** type of it: formatted text becomes plain text, copied files are lost.
- If a page freezes for more than about half a second during a paste, the next paste can overtake it. The agent sees the result in its next screenshot. `delivered` only means that a program picked up the text, not that it is in the right place.
- If the pointer rests on a GNOME notification, keys go to the notification instead of the window.

## Uninstall

```bash
npm uninstall -g stoop-cli && cargo uninstall stoopd
rm -r ~/.local/state/stoopd ~/.local/state/stoop ~/.config/stoop
rm ~/.local/share/applications/io.github.kingpinisroot.stoopd.desktop
```

## License

[MIT](https://github.com/kingpinisroot/stoop/blob/main/LICENSE)
