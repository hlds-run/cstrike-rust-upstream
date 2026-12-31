# cstrike-game

A Counter-Strike 1.6 client written in Rust. It is a reimplementation of the current Steam client
(HL25, build 10210, protocol 48) that plays on ordinary CS 1.6 servers using the game files from
your Half-Life install.

## Why

- **Same behaviour as the original.** The network protocol, movement and prediction, weapons, HUD,
  VGUI menus, console, cvars, configs and demos follow the original binaries. Servers, plugins and
  anti-cheats see a normal client, and the game plays the same. A behaviour difference that is not
  listed under [Differences](#differences-from-the-original) is a bug.
- **Safe against hostile servers.** The original client has holes a server can use: commands that
  write or delete files, downloads of `.lnk`/`.url` files, a 2012 Chromium for the MOTD, a stack
  overflow in the voice decoder, maps that crash or hang the client. They are closed here, and the
  code is memory-safe Rust.
- **Current renderer.** The renderer is built on wgpu (Direct3D 12, Vulkan or OpenGL) instead of the
  original's fixed-function OpenGL.

## Requirements

- Windows 10/11 x64. This is the platform the client is developed and tested on.
- Counter-Strike 1.6 installed through Steam. All game data is read from that install; this
  repository contains none.
- Rust 1.96 or newer.
- Optional: Steam running, with `steam_api64.dll` next to the executable (or its path in
  `CSTRIKE_GAME_STEAM_API`). It is needed for Steam authentication and Steam voice. Without it the
  client still runs.
- Optional: the WebView2 runtime (part of Windows 11) to show HTML MOTDs. Without it, MOTDs are
  shown as plain text.

## Build and run

```sh
python tools/install.py game             # builds, and lays the game out in ./game as it runs

game/cstrike-game play                   # main menu
game/cstrike-game play 1.2.3.4:27015     # connect to a server
game/cstrike-game play 1.2.3.4:27015 --steam_auth
game/cstrike-game play -- -console -windowed   # engine parameters go after --
```

`cstrike-game` is a small program over `cstrike_engine.dll`, the game itself, which it shares with
its [plugins](#plugins) together with Rust's standard library (`std-*.dll`). The script builds them
(`cargo build --release`) and puts the three side by side. Without Python, copy `std-*.dll` from the
folder `rustc --print target-libdir` names to the other two in `target/release`.

The Half-Life directory is found from `--basedir`, then `GS_BASEDIR`, then the default Steam path.

The client shares its settings with the original game:
- `cstrike/config.cfg` in the Half-Life directory;
- the registry key `HKCU\Software\Valve\Half-Life\Settings` (video mode, renderer).

### Authentication

| Mode | Ticket | Servers it works on |
|---|---|---|
| Default | placeholder ticket | `sv_lan 1` servers and servers that admit non-Steam clients (e.g. ReUnion) |
| `--steam_auth` | real ticket from the running Steam client (the account must own the game) | any server, including ones that require Steam |

### Other commands

| Command | What it does |
|---|---|
| `cstrike-game view --map de_dust2` | Fly around a map locally, without a server. |
| `cstrike-game shot --map de_dust2 --out x.png` | Render views of a map offscreen to a PNG. |
| `cstrike-game headless <addr>` | Connect without a window and log the session (test harness). |
| `gstool <command>` | Inspect and validate game content: search paths, BSP, WAD, MDL, sprites. |

`play` also has options for scripted, windowless test runs: `--hidden`, `--shot`, `--cmd`,
`--key`, `--click`, `--quit-after`. See `cstrike-game play --help`.

## Plugins

What the original does not have goes into plugins: libraries in the `plugins` folder beside the
game. [cstrike-facelift](https://github.com/moondev10/cstrike-facelift) gives the game Counter-Strike
2's looks with them. None is needed to play.

A plugin is a crate over the engine's own types:

```rust
use cstrike_engine::prelude::*;

#[derive(Default)]
struct Frags(u32);

cstrike_engine::plugin!(Frags, "Frag counter", "Your kills on the map");

impl Plugin for Frags {
    fn on_kill(&mut self, game: &Game, kill: &Kill) {
        self.0 += u32::from(kill.killer == game.me());
    }

    fn on_draw(&mut self, draw: &mut Draw) {
        draw.text(20, 20, format!("Frags: {}", self.0));
    }
}
```

`addons/frags` is a whole one, with settings and a command. To write yours:
1. Put its crate in this workspace, as `addons/frags` is (a `cdylib` that depends on
   `cstrike-engine`), and build it: `cargo build --release -p <name>`.
2. Run the game with `--dev-plugins=target/release`. It takes the plugins it finds there without
   asking, and each new build takes the old one's place while the game runs.
3. To keep it, copy its library to the game's `plugins` folder.

A plugin runs only with the build of the game it was made for. Its file is checked before any of its
code runs, and one that is new or has changed waits until you let it run: F6 (or `plugins` in the
console) lists them, with their state and the time each takes. A plugin is code that runs as the game
itself: let run only what you trust.

## Differences from the original

These are deliberate. Everything else is meant to match the original.

**Security**
- Server-sent commands cannot run commands that write or delete files, set privileged cvars or
  redirect logs (`writeid`, `condebug`, `logaddress`, `hpkremove`, …), switch the microphone on
  (`+voicerecord`), or set `ui_cmd_on_connect`, which the game runs as the player's own command.
- Values written to `config.cfg` cannot break out of their quotes.
- Downloads are limited to the formats the game reads (`bsp mdl spr wav mp3 wad tga bmp txt res sc`).
  Nothing goes under `resource/`, Windows device names are refused, and so are transfers over 64 MiB
  and more than 4 GiB in one run. What is in the downloads folder is read by the same rule. The game
  itself writes data files only, whoever chose their name.
- An address a server gives (a redirect, HLTV, `listen`) is taken in numbers only: no name is looked
  up for it.
- No name the game opens (a server's precache, sound, map, demo or music name) can leave the
  game's folders (`..`) or name a Windows device. File-consistency checks answer only for files
  inside the Half-Life folder.
- MOTD pages and HTTP downloads cannot reach this machine or its LAN unless the game server is on it,
  checked on the very addresses they connect to (no DNS rebinding).
- A multicast (`G`) reply is taken only from the server being connected to.
- The Steam API library is loaded only from `CSTRIKE_GAME_STEAM_API` or the executable's directory,
  never from the working directory.
- Malformed voice packets, maps that would overflow the stack, loop forever, never end or exceed GPU
  limits, models whose parts are within each other, and pictures, sprites, WADs or WAVs whose headers
  claim more than the file holds no longer crash or hang the client, nor fill its memory.

**MOTD.** HTML MOTDs are shown in a locked-down WebView2, not CEF 18:
- no JavaScript and no sound;
- `http`/`https` only;
- no popups, downloads, permission prompts or external protocols such as `steam://`;
- all traffic goes through a filtering proxy inside the client.

**Added**
- [Plugins](#plugins).
- `hud_fastswitch_cycle`, on by default: with `hud_fastswitch 1` a slot key takes the slot's next
  weapon at once, the grenades in turn. `0` is the original's.
- With `fps_override 1` and `fps_max` over 101, frames share the commands sent to the server: it gets
  no more of them than from the original at 101 frames a second, and the view turns and moves every
  frame.
- Options → Video → Renderer lists the graphics APIs the renderer can use.

**Not supported**
- The listen server: `map`, `career` and `load` print a refusal. Connect to a dedicated server
  (HLDS) instead.
- The software renderer and the joystick.

**Voice.** What the others say is decoded by the client's own Opus and SILK code, with Steam or
without it: a server passes on any bytes as a voice. Without a Steam client your own voice is encoded
by it too.

## Repository layout

| Crate | Purpose |
|---|---|
| `cstrike-client` (`crates/client`) | The program `cstrike-game`, which starts the engine's library |
| `cstrike-engine` | The game as one library, which the program and its plugins share |
| `cstrike-game` | The game: window, main loop, engine glue, the plugins' loading, MOTD browser |
| `cs-plugin` | The plugin interface (not in the original): what a plugin is told, may draw, replace and hook |
| `cs-plugin-file` | A plugin's file, checked before it is loaded, the player's list of those that run, their settings |
| `cs-client` | The CS client DLL: HUD, VGUI menus, view, weapons prediction, events |
| `gs-client` | Engine client: connection, sign-on, snapshots, prediction, downloads, demos |
| `gs-net`, `gs-protocol` | Protocol 48: UDP transport, netchan, bit buffers, delta codec, messages |
| `gs-pmove`, `gs-world` | Player movement and BSP collision |
| `gs-render`, `gs-studio`, `gs-effects` | wgpu renderer, studio models, temp entities and particles |
| `gs-draw`, `gs-vgui`, `gs-gameui` | 2D drawing and fonts, vgui2, GameUI (main menu, options, console) |
| `gs-sound`, `gs-voicecodec`, `gs-steam` | Sound and music, voice codecs, Steamworks API |
| `gs-console`, `gs-fs`, `gs-formats`, `gs-assets` | Commands and cvars, game filesystem, file formats, asset loading |
| `gs-serverquery`, `gs-hltv` | Server browser queries, HLTV demo player |
| `gs-common`, `gs-tool` | Shared helpers, the `gstool` CLI |

`addons/frags` is the example of a plugin. `tools/install.py` lays the game out in a folder; the rest
of `tools/` are test scripts:
- `hidden_run.py` runs a program on an invisible desktop;
- `rcon.py` sends rcon commands;
- `refshot.py` takes screenshots from the original client;
- `predbench.py` measures how far the server puts the player off the client's prediction;
- `acbench/` runs the client against a server with anti-cheat plugins.

## Development

```sh
cargo test --workspace
cargo clippy --workspace --all-targets
```

- Workspace lints deny `unsafe` except in the two FFI modules (`cstrike-game`, `gs-steam`) and for the
  two names `cstrike_engine::plugin!` exports.
- Workspace lints warn on `unwrap`, `expect` and `panic`.
- Code comments cite `docs/re/*.md`. These are reverse-engineering notes on the original binaries
  and are not part of this repository.

## License

MIT, see [`LICENSE`](LICENSE). Exception: the voice codec (`crates/gs-voicecodec`) is libopus and the
SILK SDK written again in Rust, and keeps their licences:
- libopus, BSD licence: `crates/gs-voicecodec/LICENSE-OPUS`;
- SILK SDK, Skype licence: `crates/gs-voicecodec/LICENSE-SILK`.

This project is not affiliated with or endorsed by Valve. It contains no game data and no Valve
binaries; you need your own copy of Counter-Strike 1.6.
