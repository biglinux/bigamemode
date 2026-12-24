# Architecture

Big Game Mode is a GTK4/libadwaita application for BigLinux that decides *who
tunes what* while a game runs, sets it up, shows what is really in effect and
measures whether it helped. System performance during a game belongs to
[falcond](https://git.pika-os.com/general-packages/falcond); Big Game Mode
switches falcond on and off (Turbo), writes the per-game profiles it reads,
and owns what happens *inside* the game: upscaling, frame generation and the
files a game needs for them.

One rule runs through all of it: **detect → measure → optimize → verify →
report → restore**. A change is reported only after it has been read back
from the system, "applied" is never rounded up to "improved", and without a
measurement the answer is *performance impact not measured* — a value, not an
error.

## Components

| Component | Where | Responsibility |
|---|---|---|
| UI | `bigame-engine/bigame-ui` (GTK4, libadwaita, `ksni` tray) | Never runs as root. Pages: Home (the Turbo card and the Now card), Games (the library), Optimization (tabs Overview, Tuning, Details, Network and apps), Telemetry, Records (tabs Reports, Games that crashed, Logs) and Settings; `win.go` opens a page or a page's tab (`optimization/tuning`), and a page saved by an earlier version opens where its content went (`window::migrate_tab`). Simple mode (the default, `advanced_mode = false` in `settings.toml`) hides the Tuning, Details and Logs tabs, with Play on every game and Back to normal; Settings → Advanced shows them. Icons the application uses that Adwaita lacks are in its resources, behind the icon theme's own. While a game runs, no page reads anything unless its window is the active one, the game's exit is watched through a pidfd, and the process does its disk reads in the idle I/O class (a game it starts gets the normal class back). `--background` starts it hidden in the tray (login autostart); `--diagnostics [--network]` prints the support report and exits. |
| Core | `bigame-engine/bigame-core` (library, no UI) | Hardware and capability detection, Turbo (`turbo.rs`) and its presets (`turbo_preset.rs`: a layer of session variables over Tuning while Turbo is on — DXVK/VKD3D-Proton frame caps, Wine FSR, vkBasalt, `FSR4_UPGRADE`; native games launched by Big Game Mode are capped with MangoHud's limiter), the Booster engine (`booster/`), profiles and their migration, running-game detection (`running.rs`), recommendations (`recommend.rs`), the launch pipeline (`launcher.rs`, `gamescope.rs`), AI Graphics (`graphics/`), benchmarking (`benchmark/`), network measurement, logs, health and diagnostics. |
| Helper | `bigame-engine/bigame-daemon` (root, system bus `com.biglinux.BiGameMode`, object `/com/biglinux/BiGameMode`) | The handful of writes the UI cannot do: `SaveProfile`, `DeleteProfile`, `ApplyFalcondConfig`, `SetVCacheMode`, `SetCpuGovernor`, `SetCpuEpp`, `SetGpuDpmLevel`, `SetGameBackend`, `ReleaseGameBackend`, plus the unauthenticated `Ping`. Started on demand by D-Bus through `bigame-daemon.service`. See [SECURITY.md](SECURITY.md). |
| falcond | external system service | Matches game processes by name and applies their profile — performance power profile, sched-ext scheduler (through `scx_loader`), 3D V-Cache mode, idle inhibit — and restores everything when the game exits. |

falcond, power-profiles-daemon, sched-ext, Gamescope, MangoHud, vkBasalt and
lsfg-vk are optional packages: the package depends only on what Arch's own
repositories carry. Without falcond, Turbo applies only the general settings
(the Booster) and the presets, and a game's profile saves everything but its
performance part. A missing component is shown where it would act as *Not
installed*, with the command that installs it when pacman can find the package
(`capabilities::in_repositories`) and advice otherwise.

## Turbo

Turbo off means Big Game Mode does not intervene in games; on means falcond runs
and applies per-game profiles. **Turbo's state is falcond's unit state as
systemd reports it**, never a flag of Big Game Mode's own, so it cannot say
"off" while falcond runs.

- **On:** conflicts are noted → falcond is enabled and started through
  systemd's D-Bus API and verified → the Booster applies its evidence-gated
  global plan → a report is written. falcond's configuration is not changed:
  a `handheld` profile set on a machine that is not one is a warning of
  Health, and the set is chosen in Tuning.
- **Off**, in reverse on purpose: falcond is stopped (its shutdown restores the
  profile of a running game) and disabled → the Booster journal is restored →
  report. falcond's snapshot of a running game was taken after the Booster's
  changes, so it has to be put back first.
- **On that fails** (falcond does not reach `active`): the Booster and the
  preset are not applied, a preset or journal left from before is put back,
  and the helper disables the unit again so Turbo does not come back on at
  the next boot. Home shows the error, and a click turns off whatever is
  still in force.
- **Off that Big Game Mode did not ask for** (falcond stopped from outside,
  crashed, *Hand back*): systemd's own signals tell the UI the unit went
  inactive (`systemd::UnitChanges`), and it puts the preset and the Booster
  back (`turbo::tidy_up_blocking`), off the main thread.
- falcond does not unload the scheduler its general configuration loaded when
  it stops (2.0.14, `daemon.zig`), and one killed during a game leaves the
  power profile at `performance`. The helper records both as it starts falcond
  (`before-turbo.json`) and puts them back once falcond has stopped, each only
  while it still is what falcond set: a scheduler or profile chosen meanwhile
  stays. The record has a part for each, dropped once that one is back; what
  cannot be put back is reported and stays recorded for the next try. power-profiles-daemon keeps its profile across a boot, so a machine
  that lost power under a game is treated as that crash: a record from an
  earlier boot puts `performance` back to what it was. A scheduler that was
  running before Turbo runs again after it, with its mode and arguments.
  `scx_loader` answers success to `StartScheduler` while another scheduler
  runs and changes nothing, so the helper stops that one first and reads the
  result back. falcond's request also starts a stopped `scx_loader`, which then
  loads its own default; the helper stops it again. Without a record on disk falcond is not started, and *Hand back*
  fails while anything is still to be put back.
- The service is the switch because it is the only one that works:
  stopping it restores an active profile, while
  `enable_performance_mode = false` is honoured only at start-up.
- The first time Big Game Mode changes falcond, the state it found (enabled or
  not, running or not) is recorded in `/var/lib/bigame-mode/game-backend.json`.
  *Settings → Hand back* and package removal restore exactly that.

*Measure in this game* (`bigame-core/src/benchmark/measure.rs`) runs one game by
turns with Turbo off and on through the same `turn_on`/`turn_off`, discards the
first run of each, and puts Turbo back on every path, failures included. The
window's and the tray's Turbo switches stay off meanwhile. It reads the profile
from `Standing` during each run with Turbo on, so a result says whether falcond
took part. It is offered only for a game with a direct launch command.

## Who writes what

Every setting has one owner. Two writers of the same state undo each other:
the second to restore writes the first one's value back as the "baseline".

| State | Owner |
|---|---|
| falcond on/off | Turbo, through the helper and systemd |
| Per-game performance mode, scheduler, V-Cache, idle inhibit | falcond, from the profile Big Game Mode writes |
| Power profile | falcond per game; the Booster never writes it while falcond is installed |
| Governor and EPP, wherever power-profiles-daemon runs | power-profiles-daemon, through the profile (on BigLinux its companion `power-profiles-daemon-biglinux-cpufreq` maps the profile to a governor on passive drivers); falcond asks for `performance` per game |
| Governor without power-profiles-daemon | Booster |
| GPU DPM level | the driver: the Booster never forces it; `high` pins the highest fixed state and loses the firmware's boost (−7.5 to −8.3 % on an RX 9060 XT, see [BENCHMARKS.md](BENCHMARKS.md)) |
| sched-ext scheduler | falcond, through `scx_loader`; the Booster never loads a scheduler |
| Files inside a game folder | AI Graphics |
| Gamescope, environment and frame generation at launch | the launch pipeline |
| Telemetry and network | read and measured, never tuned |

Feral GameMode is not integrated and there is no backend selector: GameMode and
falcond snapshot and restore the same state independently. When GameMode is
installed it is reported as a conflict, never removed.

Presentation settings (Gamescope, FSR/NIS, frame generation, FPS cap) and
execution settings (scheduler, V-Cache, governor, EPP, GPU DPM, power profile)
are separate layers: the launch pipeline applies what the user configured
whatever Turbo is doing.

## Booster engine

`booster/` applies the global part of Turbo: **detect → snapshot → plan →
apply → verify → report → restore**.

- Knobs: power profile, CPU governor, CPU EPP, GPU DPM level per card, V-Cache
  mode. Allowed values come from the machine; reads are never cached; write and
  verify are separate, and a mismatch means another writer.
- A knob whose baseline cannot be read is never written. Restoring puts back
  only the knobs that were applied, in reverse order.
- The planner may plan nothing. Every skip is typed: unsupported, already
  optimal, not beneficial, not restorable, owned by another component. On
  battery the plan raises nothing. Only the GPU games render on is considered.
- The journal (`$XDG_STATE_HOME/bigame-mode/booster-journal.json`, 0600) is
  written before the first change and carries the boot id, so a journal from a
  previous boot is discarded.

## Profiles and game detection

- falcond 2.0.14 reads `name`, `performance_mode`, `scx_sched`,
  `scx_sched_props`, `vcache_mode`, `start_script`, `stop_script`,
  `idle_inhibit`, `dmem_protect` and `disable_split_lock`; the helper accepts
  all of them except the two script hooks, one assignment per line (see
  SECURITY.md). Profiles are keyed on the **process name**: falcond takes the
  first command-line argument that ends in `.exe`, else the basename of
  `argv[0]`, and compares it with a profile's `name` ignoring case; never the
  install folder or the title. A user profile is laid over a shipped one of
  the same name, field by field, and falcond loads at most 64 profiles in
  all — the Profiles page warns when the user's would go past that.
- The global configuration is `/etc/falcond/config.conf`; system profiles are
  in `/usr/share/falcond/profiles/` (and `handheld/`, `htpc/`), user profiles
  in `…/user/`.
- How the two combine (falcond's source, V2): the global `scx_sched` and
  `vcache_mode` are loaded when falcond starts, as the baseline while Turbo
  is on; a profile's `none` keeps that baseline and any other value switches
  for the game. `enable_performance_mode = false` gives no game the
  performance profile, whatever its profile says. The profile editor shows a
  `none` as "General configuration" with the value it stands for
  (`optimization::effective_scheduler`, also used by Details).
- The library (`library.rs`) is the installed games, each with the profile
  that matches one of its process names, if any. Profiles are looked up for
  games, never turned into games: falcond ships profiles for titles that may
  not be installed. The user's profiles that match no installed game are
  reported apart and never deleted by a scan.
- Games come from Steam, Lutris, Heroic, Faugus and the application menu
  (`games.rs`), from the session's XDG directories (and Snap Steam's), and
  each launcher's record is checked against the disk
  before it counts: a Steam manifest needs its `StateFlags` *FullyInstalled*
  bit and a non-empty install directory; a Lutris configuration needs the
  file it would run (`exe` or `main_file`, resolved against `working_dir` or
  the prefix; `$GAMEDIR` cannot be resolved without Lutris's database, so
  such entries are skipped); Heroic's store caches and the backends'
  `installed.json` need the install directory; a `.desktop` entry in the
  `Game` category needs its program on `PATH` (past wrappers such as `env`,
  `prime-run`, `gamemoderun` or `gamescope … --`), or, for `flatpak run`,
  the application's metadata, whose `command` is the process. Entries that
  also list `PackageManager`, `Utility`, `Settings`, `System` or
  `Development` are stores and tools, not games. The Flatpak installations
  of Steam, Lutris and Heroic are read as well.
- One card per game: the same title from two launchers is folded by Steam
  or Flatpak id, install directory or launch file, in the order Steam,
  Heroic, Lutris, menu.
- **Which executable is the game's key:** Steam's own launch configuration
  (`appcache/appinfo.vdf`, versions 27–29, read-only and bounded; the
  default entry for the installed branch, skipping launchers, helpers and
  `link2ea://`-style URLs), then a ranking in which an Unreal
  `*-Win64-Shipping.exe` comes first and trial, demo, test, server, editor
  and benchmark builds last. A launcher's recorded file (Heroic's bootstrap,
  Control's DirectX selector) yields to the game it starts; a script is never
  the key (the programs beside it are ranked); native candidates must be ELF
  executables for this machine, never shared libraries; installer,
  redistributable and anti-cheat folders are skipped. Lutris titles, runners
  and folders come from its database (`pga.db`, read-only) and only the
  top-level `game:` block names the file. Heroic DLC records never name a
  game. Steam tools, SDKs, servers and VR runtimes are left out by their
  appinfo type.
- Detection is a plain filesystem read and runs off the main thread; the
  scan is cached and done again only when one of its sources (library
  folders, Heroic's and Lutris's lists, the menu) or a game's folder changes,
  or after five minutes. The grid on screen is replaced only when the
  library changed.
- The running game is identified from `/proc` without spawning processes: the
  Steam reaper tree (`AppId=`), Wine `.exe` processes, native menu games, and
  names falcond has a profile for, and the native programs of the Lutris,
  Heroic and Faugus library. Launchers, store clients and their services
  (EA app, Ubisoft Connect, GOG Galaxy, Rockstar, Battle.net, Epic Online
  Services), anti-cheat services, wrappers (Gamescope, umu-run, bwrap…),
  game streaming and Big Game Mode itself are never taken for a game. Among
  candidates, the game is the one that used CPU *since the last look* and
  submits GPU work, not the one open longest.
- What a running game really got is read from it, never from settings:
  MangoHud, vkBasalt and lsfg-vk count only when mapped in the game process
  (frame generation only with lsfg-vk mapped *and* an entry for the game),
  Gamescope only in the game's process tree, a scheduler only when
  `/sys/kernel/sched_ext` reports one (`running::in_game`, Home's "In the
  game" line). When lsfg-vk's file changed after the game started, Home says
  that turning it on or off waits for the next start.
- A game that closed with an error is told from one that was quit
  (`game_crash.rs`, `crash_watch.rs`). Big Game Mode is not the game's
  parent, so it reads what a crash leaves, only what was left while the
  game ran: REDengine's `ReportQueue`, Unreal's `Saved/Crashes` (not an
  `Ensure` or a hang), Unity's `Crashes` under the prefix's `Temp`, a crash
  reporter still open, and how the process ended from a pidfd held since
  the game was found (Linux 6.15's `PIDFD_INFO_EXIT`): a crash signal, or,
  for a Windows game, the low byte Wine keeps of the exception that ended
  it (5 for an access violation). SIGKILL is a quit unless the kernel's
  log says its out-of-memory killer sent it to the game's pid; SIGTERM and
  any other exit code are a quit. What was in the game is its environment, read once at the
  start, and the layers mapped in it a minute and a half in; nothing is
  read in between. The fix offered keeps vkBasalt, FSR 4 (`FSR4_UPGRADE=0`
  and `PROTON_FSR4_UPGRADE=0`: Valve's Proton upgrades only at exactly
  `1`) and Wine FSR out of that game's own launch settings.
- What the world knows about a game (`game_info/`) is information only:
  `ProtonDB`'s summary per Steam `AppID` (24 h), Are We Anti-Cheat Yet?'s
  list as one file for the library (12 h, `If-None-Match`, validated
  before it replaces the kept one), and Steam's player counts (15 min, as
  Steam caches them) and "Most Played" chart (the day's peak, top 100).
  "Native" is appinfo's `common/oslist`, read locally, for a game Steam
  installed, and `DetectedGame::runs_on_linux` for another launcher's (a
  file Big Game Mode can start directly). Another launcher's Windows build
  is looked for on Steam's store search (`steam_search.rs`) by its title:
  an app whose normalised name equals it, else one that differs only by an
  edition's name, never a sequel, DLC or soundtrack; kept a month when
  found and a week when not, at most 20 a pass, the first failure stopping
  the search for a while. What the three sources say of that `AppID` is
  shown as the Steam version's (`Info::steam_version`). A game with no
  Steam `AppID` is matched in the anti-cheat list only by its exact title
  when one entry has it. Every request is
  `curl` with an argument vector, HTTPS only, capped in size and time; a
  source that fails or asks to wait (`Retry-After`) is left alone, longer
  each time. A pass runs only with the library on screen in the active
  window and no game running, and stops between requests when a game
  starts. Nothing it learns changes a profile or a launch.
- When an unknown game starts with Turbo on, a notification offers a profile.
  The recommendation writes only falcond's fields and says where each value
  comes from: `performance_mode` on AC power only, `scx_sched = none` unless a
  scheduler was measured faster, `vcache_mode` explicit, `idle_inhibit = true`.
- Profiles written by older Big Game Mode versions are migrated: re-keyed to the
  game's executable, cleaned of fields falcond ignores, backed up first and
  never deleted when unresolved.

## Launch pipeline

- There is one Gamescope argument builder, and it cannot be called without the
  capabilities parsed from `gamescope --help` of the installed binary; an
  unsupported request is reported, not silently dropped. Gamescope per game:
  Auto, Enabled or Disabled.
- `LaunchPlan` takes the machine as a `Host`: real launches detect it, tests
  describe it, so tests pass the same in a desktop session, over ssh or in a
  build chroot.
- Games started from Big Game Mode run in their own process group, so ending one
  ends everything it started, including a wrapper script's game.
- `steam -applaunch` is not wrapped: it starts the client, not the game. A game
  started through the Steam client gets falcond's profile (falcond matches its
  process) and AI Graphics (the files are in its folder), but not the launch
  pipeline's Gamescope and environment settings.
- **Harmony policy** — two technologies doing the same job never run in series:
  - lsfg-vk selected without its `Lossless.dll` is switched off for the launch;
  - a game with OptiScaler installed launches without Wine FSR and without a
    Gamescope render size (second upscalers), and without lsfg-vk
    (`DISABLE_LSFG=1 DISABLE_LSFGVK=1`, 1.x's and 2.x's names) when OptiScaler generates frames — chosen on the page,
    or switched on later from OptiScaler's overlay, which writes the
    `OptiScaler.ini` in the game;
  - global settings are never changed by this; only the launch is.
- Nested Gamescope gets `--expose-wayland` where the build has it: without
  it a game that prefers Wayland (vkcube, SDL3) inherits the desktop's
  `WAYLAND_DISPLAY` and Gamescope's WSI layer ends it at start. vkBasalt is
  switched off for the Gamescope process and back on for the game
  (`env -u DISABLE_VKBASALT ENABLE_VKBASALT=1 <game>`): Gamescope otherwise
  loads it itself, filters its own output after FSR, and removes
  `ENABLE_VKBASALT` from the game's environment.
- vkBasalt reaches games only (`vkbasalt_layer.rs`). Its switch never goes
  into `environment.d` or the session: there it reached every Vulkan
  program, and vkBasalt 0.3.2.10 crashes one that makes a device to compute
  rather than to show (a local AI's `llama-server`, `vulkaninfo`). Tuning's
  or a Turbo preset's vkBasalt is a copy of vkBasalt's manifest in
  `~/.local/share/vulkan/implicit_layer.d`, enabled by `SteamEnv=1` (set by
  Steam in its games only, as for its own overlay layer; the Steam Runtime's
  container takes it in) and disabled by any `ENABLE_VKBASALT`, so a game's
  own `1` or `0` from its profile wins without loading vkBasalt twice.
  Games Big Game Mode starts get `ENABLE_VKBASALT=1` for that launch; games
  another launcher starts get vkBasalt from their profile only. Steam's
  Gamescope wrapper gives Gamescope `ENABLE_VKBASALT=0` as well, since it
  runs where Steam marks the game.
- lsfg-vk re-reads its file for a game that started with an entry and then
  applies a new multiplier, but it neither starts nor stops generating for a
  running game; on and off take effect at the next start. The layout older
  Big Game Mode versions wrote, which makes lsfg-vk ignore the whole file, is
  converted when the application starts (a copy is kept as
  `conf.toml.bigame-legacy`), and so is a 1.x file once the package has moved
  to 2.x (`conf.toml.bigame-v1`).
- MangoHud per game is written where the game's launcher reads it. On uses
  MangoHud's Vulkan layer (`MANGOHUD=1`), Forced its wrapper, which also
  reaches OpenGL games.
  - Steam: the launch option. A game played with Steam's defaults has no
    block in `localconfig.vdf`; one is created, in every Steam account of the
    user, only while Steam is closed, and the choice is saved only after the
    options read back.
  - Heroic: `GamesConfig/<app>.json` (`showMangohud` for Forced, `MANGOHUD=1`
    in its environment options for On), only while Heroic is closed: it keeps
    game settings in memory and writes them back.
  - Lutris: `mangohud: true` in the game's `system:` block.
  - Other keys are kept, the original is backed up once, Off removes what was
    added. A Flatpak Heroic or Lutris cannot see the system's MangoHud (Heroic
    refuses to start the game with its switch on) until
    `org.freedesktop.Platform.VulkanLayer.MangoHud` for its runtime is
    installed; the toast and a health check name the command.
  - Any other game gets it when Big Game Mode starts it.
- A game's lsfg-vk values are read from lsfg-vk's own file (an entry the
  general switch set aside included), never from the copy in the falcond
  profile; saving a profile while the general switch is off sets the entry
  aside instead of switching it on.
- The format is the installed lsfg-vk's, read from its library (`fg::installed`),
  never assumed:
  - 1.x (`liblsfg-vk.so`): `version = 1`, `[global] dll` and `[[game]]`
    entries (`exe`, `multiplier` ≥ 2, `flow_scale` 0.25–1.0,
    `performance_mode`, `hdr_mode`, `experimental_present_mode`).
  - 2.x (`liblsfg-vk-layer.so`, checked with its own `lsfg-vk-cli validate`):
    `version = 2`, a `[global]` section that must be there, and `[[profile]]`
    entries (`name`, `active_in` — matched against the Wine executable, the
    process name or Steam's app id —, `multiplier`, `flow_scale`,
    `performance_mode`, `override_present_mode`). 2.x refuses a file without
    a profile, so a placeholder that matches nothing keeps it valid; it has
    no HDR mode and presents with FIFO or the game's own mode, and the
    profile editor offers exactly that.
  - One invalid value — in 2.x, one unknown key — makes it ignore the whole
    file, so off is *no entry*, never `multiplier = 1`. Big Game Mode touches
    only the entries it wrote (recorded in its state directory), never edits
    a 2.x profile lsfg-vk-ui shares between games, never sets aside or takes
    an entry the user made in lsfg-vk-ui, and replaces the file atomically
    (through a dotfile manager's symlink) for lsfg-vk's live reload. The
    layer is 64-bit only, runs on the game's GPU, and its
    `disable_environment` (`DISABLE_LSFG` in 1.x, `DISABLE_LSFGVK` in 2.x)
    switches it off.
- The configuration file names the `Lossless.dll`, but the shaders come from
  it, and lsfg-vk 2.x cannot use one from an older Lossless Scaling: the
  profile loads, the swapchain fails, and Shadow of the Tomb Raider closed
  at start. So a DLL is asked of lsfg-vk itself (`fg::check_dll`: its
  `lsfg-vk-cli benchmark`, one second at 64×64, saved until the DLL or
  lsfg-vk changes). One it cannot use is not *ready*: frame generation is
  refused for a game with the reason, a launch leaves lsfg-vk off, and the
  health check and the DLL row say to update Lossless Scaling.
- **One frame limiter per launch** (`launcher::Cap`): the game's own Gamescope
  `-r` wins; otherwise DXVK/VKD3D-Proton's cap for a `.exe`, MangoHud's for a
  native game, Gamescope's `-r` only for a native game without MangoHud. The
  matrix has the limiter pairs as conflicts.
- **What reaches the game is the plan's, not the UI's environment:** what a
  preset no longer in force left in the inherited environment is removed
  (`LaunchPlan::unset`), and a switch the plan turns off is set to `0`.
- **Hybrid offload variables go to the game**, after Gamescope's `--`, never
  into Gamescope's own environment (it would then composite on a GPU that
  drives no display).
- **vkBasalt stays in the game** under Gamescope in Steam's launch options
  (`env DISABLE_VKBASALT=1 gamescope … -- env -u DISABLE_VKBASALT
  ENABLE_VKBASALT=1 %command%`) and in Heroic (a recorded `wrapperOptions`
  entry), as in Big Game Mode's own launches.
- **A change to Steam or Heroic is whole or not made** (`launcher_change.rs`):
  what is about to be written is noted first
  (`~/.local/state/bigame-mode/{steam,heroic}/unfinished.toml`), then Big Game
  Mode's record and settings, then the launcher's files. A note left by a
  program that ended half-way is taken back at the next start or before the
  next change, once that launcher is closed.
- **Steam's launch options** are split as the shell splits them (quotes kept;
  any word containing `%command%` is the command), read and written in
  Steam's escapes, and never get a second Gamescope inside one the user
  typed. Every word Big Game Mode adds is recorded (`steam_env`,
  `mangohud/steam-added.toml`, `steam_fsr4_upgrade`), and only those come out.
  The `localconfig.vdf` backup is the file before the first change.
- **Flatpak Steam** is closed and started with `flatpak run
  com.valvesoftware.Steam`; a Gamescope or MangoHud launch option is refused,
  naming the install command, while its Flathub extension is missing.
- Games launched directly run in their own folder (`env -C`), Lutris games
  with their `working_dir` and `args`.

## AI Graphics

`bigame-core/src/graphics/` runs when the user opens a game's AI Graphics page,
and at launch only to answer "did Big Game Mode install something here?". No part
of it needs root.

- **Flow:** scan → report → plan → Apply (fetch the OptiScaler release the
  game's version choice names, verify it, build the payload, apply it as a
  transaction) / Update (to a newer release, keeping the previous one to Go
  back to) / Repair (put back missing and changed files of the installed
  release) / Restore (remove what Big Game Mode placed and put every original back). A
  file a game update or another program changed is replaced only when the user
  agrees. It then becomes the original Restore puts back, and the older one is
  kept as a copy. Runtime status comes from the game's mapped libraries and an
  `OptiScaler.log` written since the process started. The page tells
  *selected* (not applied), *configured* (applied, game not running),
  *loaded*, *active* and *failed* apart (`graphics::choice_state`); its
  choice rows are built once and never rebuilt, so choosing does not move
  the page.
- **Modules:** `pe` (import tables and file versions by positioned reads),
  `scan` (upscalers and their versions, proxy-DLL owners by content,
  anti-cheat markers), `report` (each value with its confidence: fact,
  detected, likely, assumed), `rules` (the compatibility matrix as code),
  `plan`, `optiscaler`, `versions` (which release a game gets: the tested
  one, the latest stable, or one kept), `gamedb` (a short list of per-game
  facts detection cannot read, measured results among them, carried in the
  program, extended by the user's own), `manifest`,
  `transaction`, `ingame` (the game's own upscaler switch, in its Wine
  registry), `runtime`, `support` (a redacted report archive), `config`,
  `text` (translatable templates), `backend` (the three backends — the
  game's own, OptiScaler, the external AMD neural component — with their
  capabilities as data and what each is missing on this machine),
  `fsr4_upgrade` (FSR 4 through Proton: the one launch option, written with
  Steam closed and verified in the running game), `external` (the AMD
  neural component: detected, explained, linked, never placed), `diagnose`
  ("why is AI Graphics not working?" as findings with a level, what was
  found and what to do); the facade is `graphics/mod.rs`, per-game
  choices are in `game_settings.rs`.
- **Backends** (`backend.rs`). Capabilities are data; `check(backend,
  &Report)` returns *available* or the list of what is missing, so a page
  never greys a control out without saying why.

  | | The game's own | OptiScaler | AMD neural, external |
  |---|---|---|---|
  | GPUs | any | AMD, NVIDIA, Intel | AMD RDNA 3 / 4 |
  | Game | any | 64-bit Windows game (Proton) | 64-bit Windows game, DirectX 12, ships the FidelityFX API |
  | Jobs | upscaling, frame generation | upscaling, frame generation | neural rendering, on top of the game's own FSR, never with OptiScaler |
  | Files placed | none (one Steam launch option at most) | `dxgi.dll`, `OptiScaler.ini`, FidelityFX / XeSS runtimes, backed up | none: `managed: false`, no manifest |

  A manifest records the backend that placed its files (older manifests
  read as OptiScaler's); nothing removes files Big Game Mode does not manage.
- **Evidence** for every claim the page makes:

  | Claim | Evidence |
  |---|---|
  | OptiScaler loaded, active or failed | `/proc/<pid>/maps` and an `OptiScaler.log` written since the process started |
  | FSR 3.1 through OptiScaler | its log (`Fsr4Update: false`, or the provider missing) |
  | OptiScaler's frame generation running | its log's `FSRFG_Dx12`/`XeFG_Dx12` lines; `Can't init FG Feature` means it did not start, whatever the ini asks |
  | FSR 4 through Proton, the game's own FSR | `FSR4_UPGRADE=1` in the running game's environment **and** `amdxcffx64.dll` mapped |
  | DLSS-NR-on-AMD active | its proxy mapped and its log's "loaded into" banner since the process started |
  | The GPU the game renders on | DRM fdinfo of the render node it submitted work to |

- **FSR 4 through Proton** (active only with `FSR4_UPGRADE=1` in the running
  game's environment *and* the provider mapped; a variable set to `0` is off)
  needs RDNA 4 for the FP8 model (RDNA 3 runs the
  slower INT8 build), a game that exposes FSR 3.1 through the FidelityFX API
  (`amd_fidelityfx_dx12.dll`), Proton's provider (`contrib/amdxcffx64.dll`,
  copied into each prefix's `system32`) and `FSR4_UPGRADE=1` (Valve) or
  `PROTON_FSR4_UPGRADE=1` (GE-Proton), which Wine's `amdxc64.dll` reads with
  `getenv`. Success shows as `Replaced FSR3 with FSR4!` in Wine's `amdxc`
  channel. `WINEDLLOVERRIDES=amdxcffx64=n`, `DXIL_SPIRV_CONFIG` and a copied
  DLL, seen in older guides, are not needed and not written. DirectX 12 is
  verified; Vulkan games are untested.
- **The AMD neural component** needs AMD's Windows HIP runtime
  (`amdhip64_7.dll`, from the Adrenalin driver) in the prefix. Proton ships
  none and no Linux package provides one, so under Proton it is reported as
  not currently compatible.
- **Decisions:**
  - OptiScaler goes in only as `dxgi.dll`, which Proton loads natively from
    the game folder with no `WINEDLLOVERRIDES`. Every DLL slot is read, not
    only `dxgi.dll`: another tool's proxy, an OptiScaler Big Game Mode did not
    place (in any slot) or DLSS-NR-on-AMD stops the plan instead of being
    overwritten; ReShade, Special K and ASI Loader are named as conflicts. A
    game-list `proxy` other than `dxgi.dll` means not installed until launches
    write the DLL override.
  - Vulkan games get no OptiScaler for now: a Vulkan game need not load
    `dxgi.dll`. OptiScaler's frame generation is for DirectX 12 games only,
    and the Vulkan backend in the ini matches the runtime placed for it.
  - Anti-cheat blocks injection in every mode, with no override; the game's
    own upscaler is still suggested as an in-game setting. Anti-cheat is
    looked for by name with no entry limit (from the root down, and around
    every folder on the way to the executable), a link is judged by its name
    and its target's, and a folder too large for the full scan, or with a part
    that cannot be read, gets nothing injected. Such a game is not pointed to
    a layer such as lsfg-vk either. Repair, Update and Apply changes
    check again before placing anything.
  - DLSS through OptiScaler needs the game's own `nvngx_dlss.dll` (Big Game
    Mode never places one). XeSS from the game's own XeSS is not installed —
    nothing to gain — and the game's `libxess.dll` is never replaced.
  - The RDNA generation (FSR 4 needs RDNA 4) is read from the GPU's graphics
    IP version in sysfs (`ip_discovery`, GC 12 = RDNA 4), so new SKUs and
    APUs (Phoenix, Strix) are known before the PCI database names them; DLSS
    support falls back to the NVIDIA driver's own model name.
  - The GPU a game renders on is observed, not assumed: every NVIDIA card is
    discrete (the proprietary driver publishes no VRAM in sysfs), an Intel one
    when it is off the root bus; a running game's GPU is the one behind its
    open `/dev/nvidiaN`, then the card it has submitted work to (DRM fdinfo:
    `drm-engine-*`, `drm-cycles-*`). Any Vulkan program opens every render
    node just to enumerate the GPUs — on the reference desktop Shadow of the
    Tomb Raider holds the Vega's node with 12 KiB and no work next to the
    RX 9060 XT's with gigabytes and seconds of GPU time — so an open node
    proves nothing. Before any work there is no answer and the expected GPU
    is shown; only a driver without fdinfo falls back to "the non-boot card".
    With two GPUs the plan says which one it is for until the game runs.
  - DLSS is offered only on a card known to be RTX (from its PCI database
    name); an unknown model is unknown, not
    "yes". On an NVIDIA card without DLSS the ini sets `[DLSS] Enabled=false`:
    OptiScaler otherwise enables its DLSS path on any NVIDIA GPU, and on a GTX
    the game exited at start.
  - Frame generation is never automatic; OptiScaler's is Experimental.
  - FSR 4 is never claimed. The UI says "FSR 3.1" when OptiScaler's log proves
    it (FSR 4 off, or AMD's runtime missing — a warning, not a failure), and
    "FSR" otherwise: which model runs is only shown by OptiScaler's overlay.
  - A game that ships AMD's FidelityFX API keeps its own FSR: Proton upgrades
    it to FSR 4 when the game runs with `FSR4_UPGRADE=1`, so the plan writes
    that one launch option (Steam closed, backed up, read back) and installs
    nothing. The page says "FSR 4 expected" until the running game shows the
    provider mapped and the variable in its environment; measured on the
    reference desktop, OptiScaler on such a game was 6 % slower.
  - Three jobs, one owner each: upscaling (`plan.backend`), frame generation
    (`plan.frame_generation`: none, the game's own, OptiScaler's, lsfg-vk)
    and neural rendering (the external component's status). Two owners of a
    job never run in series.
  - The AMD neural component (DLSS-NR-on-AMD) is `managed: false`: its
    license forbids redistribution and modification, so Big Game Mode detects
    it by content, lists what it is missing (on Linux today: AMD's Windows
    HIP runtime and the user's own model), links the official page and never
    downloads, places or removes it. Under Proton it is "not currently
    compatible", and the page says Experimental.
  - A newer OptiScaler release is offered on the game's page — Update, Skip,
    Keep this version — and never applied by itself or at launch. An update
    has both releases verified in the cache before the game changes, and puts
    the previous one back if the new one fails.
  - What was measured reaches users through the game list: OptiScaler is
    Recommended for a game the list prefers it for (Shadow of the Tomb Raider,
    measured faster on both test machines), never against native DLSS on
    RTX. Nothing is measured or recorded on the user's machine.
  - The game list can name a game's default API, prefer the game's own
    upscaler, OptiScaler or nothing, record a tested version, or block
    injection — never unblock a game with anti-cheat.
  - It can also say where a game keeps the switch for the upscaler
    OptiScaler takes over (Shadow of the Tomb Raider: `XESS` in its
    registry). Apply then switches it on when it is off — a preset the
    player chose is left alone — and records the old value in the manifest
    for Restore (module `ingame`). Only DWORD values under
    `HKEY_CURRENT_USER` in the game's own Proton prefix, and only while no
    process runs in that prefix: Wine's server writes its in-memory copy of
    the registry back when it exits.
  - Files Big Game Mode added are not counted as the game's own upscalers.
  - Only the Apply button changes a game's files, and not while the game —
    any process of this user mapping a file under its folder — runs.
  - An apply interrupted by a crash or power loss is rolled back when the
    application next starts.
  - A record follows a game moved with Steam's "Move install folder" (the old
    folder is gone); while the old folder still exists, nothing is changed in
    either. A game with no Steam id is recorded under a hash of its folder, so
    a moved one is found by its process and title, and only when the new
    folder holds a file that was placed (`graphics::record_key`). A record
    that cannot be read blocks Apply but still protects launches. A file
    already there in another letter case is the one backed up and replaced; a
    symlink where a file was placed is left alone.
  - Restore puts the files back even when the game's own registry setting
    cannot be put back yet (the prefix was deleted: nothing to restore); the
    setting stays recorded and the next Restore tries again. An original whose
    folder a game update deleted is kept, and the rest is restored. Restoring
    every game reports each record it could not act on. Edited
    configurations and orphaned backups are listed (`state/kept.json`) and
    shown in the support report.
  - Update and Apply changes carry the settings the user changed in
    OptiScaler's overlay into the new `OptiScaler.ini`, except the keys Big
    Game Mode owns.
  - The cached releases keep a SHA-256 per file; a damaged file is unpacked
    again from the kept, re-hashed archive, and fetches of one release are
    serialised with a lock.
- **Compatibility rules:** never two upscalers or two frame generators in
  series; each verdict says what it rests on (tested here, upstream, or the
  principle); a pair nobody has established is *unknown*, not "supported".
- **Scope:** the "DLSS 5" of some community tools is a leaked NVIDIA build;
  nothing from that path is bundled, fetched or suggested. A game that ships
  DLSS itself is simply "native DLSS".

## The pages, and where each state comes from

- **Home** is the one control: Turbo, and the running game.
- **Profiles** is the games, with an instant search (title or launcher) and
  filters (with or without a profile, launcher) over the cards already built.
  Every action on a game is in its card's menu —
  Launch (Turbo), Create with Wizard, Edit, AI Graphics, Measure the
  difference, Restore the game's graphics, Delete — and only the ones that
  apply are shown (Launch for a Steam id or a launcher command, Measure only
  for a direct command, Restore only with files installed).
- **Tuning** is the *general configuration*: falcond's settings (through
  the helper) and the launch settings (`video.toml`, the session
  environment). A change sends the helper only the settings that changed. It
  sets them in the file as it is at that moment, and puts right what would
  keep falcond from starting (a quoted name, a word for a number); every other
  line and comment of `config.conf` stays. The page reads both files again
  each time it is shown, and one that cannot be read shows its error in place
  of the controls. Restore Defaults and Back to normal (`tuning_defaults`)
  reset what the page shows, after copying the files that change to
  `$XDG_STATE_HOME/bigame-mode/before-restore/`.
  A game's profile and the profile wizard show the same
  sections with the same rows (`widgets::optimization`, over
  `bigame_core::optimization`), for one game; the wizard builds exactly the
  `GameOptimization` the editor edits and saves it with the same call.
  Software that is not installed is a *missing* row with the command;
  hardware that cannot do something is a *not supported* row. Switching on a
  technology that collides with one already on (Wine FSR and Gamescope
  upscaling; lsfg-vk and OptiScaler's frame generation) asks which to keep,
  from the one compatibility matrix (`graphics::rules`); a configuration that
  already has both is named with the two ways out. A game's OptiScaler never
  changes the general settings: the launch leaves Wine FSR
  (`WINE_FULLSCREEN_FSR=0`) and the Gamescope render size out for that game,
  and the page says so.
- **Every page** is laid out by `widgets/layout.rs`, the layout Telemetry
  set: a scrolled page clamped at 1280 px, section titles, and cards with an
  icon and a title in the header. Settings groups stay
  `AdwPreferencesGroup`s and are drawn as cards by the `.bgm-cards` rules
  (a group that is a section around cards of its own is `.plain-group`).
  `Page::columns` puts groups of setting rows side by side from 1000 sp and
  `Page::card_columns` cards from 760 sp; only breakpoints move them.
- **Telemetry** is the live charts (`views/telemetry.rs`): processor,
  memory, disk and network from `bigame_core::system_telemetry` (one file
  each, counters turned into rates between two readings), and one card per
  GPU from `gpu_telemetry::sample`. Read once a second off the main thread
  while the page is in front of someone (5 s unfocused, nothing behind a
  game); the ping, a process, every 5 s on its own. The layout is fixed:
  one-line labels that ellipsize, tabular figures, charts of a fixed height
  and scale (`sparkline::chart`, newest point at the right edge), and an
  `AdwBreakpointBin` that only turns rows into columns (4 → 2 × 2 → stacked
  GPUs → one column).
- **Optimization**'s Overview and Details tabs are what is really
  happening. One reading
  (`bigame_core::overview::Snapshot`) taken off the main thread every 3 s
  while one of those tabs is on screen (6 s unfocused), at once when one is
  opened, and again when falcond's
  status file or the running game changes, feeds the overview chips, the
  Performance rows (Turbo, falcond and the profile it applied, the power
  profile, the scheduler, 3D V-Cache) and the Video pipeline rows
  (Gamescope, Wine FSR, vkBasalt, lsfg-vk, MangoHud, AI Graphics). Each row
  is one of eight states — active, waiting for a game, configured but not
  detected, configured (not readable), off, missing dependency, not
  supported, error — decided by pure functions in `overview.rs`
  (`feature_state`: configured × installed × game running × detected), so
  *configured* is never shown as *active*. The row's body holds what it
  means, the evidence (which file, which `/proc` entry) and the fix. The
  Problems group classes the health checks and the runtime findings as
  fixable (a command to copy), needs you, hardware or information; hardware
  limits are never errors. The network, the background load, Steam's broken launch options and the support report
  complete the page. No system fix is ever run from it: a fix is a command to
  copy. The page's own actions are limited to what the user asks for there —
  clearing Steam's broken launch options, pausing, resuming or closing a
  background program — each confirmed first.
- **falcond's "Proton" profile** is explained wherever it appears: it is
  falcond's general profile for a Proton game without one of its own, not
  the game's.

## Interface themes

The UI has two designs and one colour scheme choice (Settings → Appearance,
kept in `settings.toml` as `theme` and `color_scheme`; `theme.rs`). A new
installation opens in Gamer + Dark: a missing `settings.toml` means a first
run, and a file without the keys keeps its old meaning (Default, the
desktop's scheme), so an existing choice never changes (`settings.rs`,
`Settings::from_file`). The first save writes the values out.

- **Default** is libadwaita plus `style/style.css`, unchanged.
- **Gamer** is `style/gamer.css`, a second stylesheet added at
  `STYLE_PROVIDER_PRIORITY_APPLICATION + 1` and removed to go back, so
  Default never inherits from it. It maps libadwaita's named colours onto
  its own tokens (`--gm-*`: surfaces, text, borders, accents, radii,
  shadows, durations), so stock widgets and `style.css` follow without a
  widget being built differently, then reshapes a few components
  (navigation, cards, primary buttons, switches, progress, the Turbo
  control, the game library).
- Light and dark are media queries in the one Gamer stylesheet. GTK answers
  an application stylesheet's `prefers-color-scheme` from the provider's
  own property, which libadwaita sets only on its stylesheet; `theme.rs`
  sets it from the scheme libadwaita resolved and follows its changes.
- Charts read `bgm_chart_color` (Gamer defines it) before `accent_color`,
  so Default draws them as before.
- High contrast from the desktop shows Default whatever the choice.
- Effects are static: no blur, no looping animation, transitions only on
  hover and state changes, so the theme costs nothing while a game runs.

## Where data lives

User paths follow the XDG base directories (`paths.rs`); with `HOME` unset the
home directory comes from the password database, never from a shared
directory.

| Path | Content |
|---|---|
| `/etc/falcond/config.conf` | falcond's global configuration (written by the helper) |
| `/etc/falcond/profiles/user/<process>.conf` | per-game falcond profiles, written by the helper, for a falcond built as BigLinux builds it; a plain build reads `/usr/share/falcond/profiles/user/` instead. The directory is read from the installed falcond, and profiles found in the other one are moved to it |
| `/var/lib/bigame-mode/game-backend.json` | how falcond was before Big Game Mode took charge |
| `/var/lib/bigame-mode/before-turbo.json` | the power profile and scheduler in force before Turbo, until both are back |
| `/var/lib/falcond/status`, `/tmp/falcond_status` | falcond's status, read only when it is a root-owned regular file |
| `$XDG_CONFIG_HOME/bigame-mode/` | `settings.toml` (window, last page, theme; absent on a first run), `video.toml`, `gamescope.toml`, `games/<process>.toml` |
| `$XDG_STATE_HOME/bigame-mode/` | Booster journal, last Turbo report, profile-migration backups, `turbo-preset-active.toml` (the preset in force and the user's own values before it), `lsfg-vk.toml` (lsfg-vk entries Big Game Mode wrote or set aside), `mangohud/steam-added.toml`, `crashes.json` (the last 20 games that closed with an error) |
| `$XDG_CACHE_HOME/bigame-mode/game-info/` | `store.json` (ratings, counts and their readings, when each source last answered and why one does not), `anticheat-games.json` and its `ETag` |
| `$XDG_CONFIG_HOME/bigame-mode/vkbasalt-cas.conf` | the CAS-only vkBasalt file the Visual quality preset points `VKBASALT_CONFIG_FILE` at |
| `$XDG_CONFIG_HOME/bigame-mode/graphics-games.toml` | the user's own AI Graphics game list (optional) |
| `$XDG_STATE_HOME/bigame-mode/graphics/<game>/` | AI Graphics manifests and backups |
| `$XDG_CACHE_HOME/bigame-mode/graphics/optiscaler/<version>/` | the downloaded, verified OptiScaler releases with their archive (Repair unpacks from it); after Apply, Update, Reinstall, Restore and removal only the releases a manifest names (installed, or kept for Go back) and those fetched in the last day stay |
| `$XDG_CACHE_HOME/bigame-mode/graphics/optiscaler/releases.json` | the stable releases GitHub lists with a checksum, refreshed at most daily |
| `$XDG_CACHE_HOME/bigame-mode/benchmark/` | MangoHud captures of *Measure in this game* |

## Network, logs and the application's own cost

- Network is measured, not tuned: a DNS benchmark with hand-built UDP
  queries (median, p95, jitter, loss), the default-route interface and its
  queue discipline. fq_codel/CAKE, disabling IPv6, jumbo MTU, BBR and NIC
  offload changes are deliberately not applied. The one change offered is
  the user's own choice of DNS server from the comparison, through
  NetworkManager (`nmcli`), with a way back.
- The UI's own cost while idle: one D-Bus service thread (a current-thread
  runtime, not one worker per CPU), the tray on its own thread (updates go
  through a channel, never blocking GTK), the game watcher, and no frame-clock
  callback or looping animation on a page that is not on screen.
- Every record the UI sends to the journal carries its subsystem
  (`BIGAME_SUBSYSTEM`) and, when the event names them, `BIGAME_GAME`,
  `BIGAME_PID`, `BIGAME_PROCESS`, `BIGAME_PROFILE`, `BIGAME_LAUNCHER`,
  `BIGAME_APP`, `BIGAME_PRESET` and `BIGAME_OPERATION`:
  `journalctl BIGAME_GAME=SOTTR.exe` gives one game's story.
- falcond's unit is followed through systemd's signals and re-read once a
  minute, every 10 s only when systemd refuses the subscription. Its status
  file is watched with inotify, never polled. A status file
  left by a stopped or killed falcond is believed only while falcond runs. The game
  watcher reads `/proc` every 5 s without spawning a process. Details reads
  only while it is on screen; its snapshot spawns no process (no
  `gamescope --help`, no `systemctl`).
- The Logs page reads the journal with one `journalctl -o json` call,
  incrementally, only while it is on screen: falcond, the helper, the UI,
  `scx_loader`, power-profiles-daemon, Gamescope, Big Game Mode's Polkit records
  and the kernel's GPU and sched-ext messages. What says nothing to act on —
  a scheduler's start-up dump (scx_lavd prints some 50 lines per Turbo on),
  the kernel's notes on how a scheduler was built, Wine's `fixme:` — is
  debug: left out of "All", shown under its own source.

## falcond behaviours worth knowing

Checked against falcond 2.0.14's source (the version BigLinux ships); 2.0.2,
where the reference measurements were made, behaved the same unless noted.


- Activation applies the profile and deactivation puts the previous state
  back; SIGTERM deactivates before exit; SIGHUP reloads and re-reads
  `user/`, but applies the global scheduler and 3D V-Cache mode only at
  start-up, so the helper restarts falcond when one of those changes. The **power profile it puts back is the one in use when the
  service started**, not the one before the game: on the reference desktop,
  falcond started in balanced, the profile was switched to power-saver, a
  profiled process ran and balanced came back; started in performance, every
  game ended in performance. Turbo off and on again makes falcond take the
  current profile as its baseline. The helper reloads falcond with SIGHUP through systemd,
  never with a restart, which would tear down a running game's profile.
- If falcond is killed with SIGKILL while a profile is active, systemd restarts
  it and the new instance snapshots the boosted state. Big Game Mode does not
  paper over that with a second writer; Optimization → Overview warns when
  systemd has restarted falcond.
- A user profile with the same name as a shipped one (ignoring case) is laid
  over it field by field (2.0.14; 2.0.2 ignored it). At most 64 profiles are
  loaded, shipped and user ones together.
- 2.0.2 missed games whose main thread renames itself (Cyberpunk's
  `GameThread`); fixed in 2.0.3. Details explains a profile that is not
  applied for that reason only on an affected version.
- New processes are checked at once only when they are `.exe`, a Wine loader or
  already known; others wait for falcond's rescan (9 s).
- Scheduler switching needs `scx-tools` (`scx_loader`); without it every
  switch fails.

## Hardware notes

- **The games' GPU** (`hardware::pick_render_gpu`): only cards that can
  render count — firmware framebuffers (simpledrm, efidrm…), a BMC's virtual
  console and devices bound to `vfio-pci`/`pci-stub` or to no driver are
  listed but never chosen; cards with a 3D engine come first, discrete before
  integrated, VRAM compared only when every candidate reports it (NVIDIA's
  driver and i915/xe do not), then the card that drives a display, then the
  first by number. An AMD APU is told by its `vddnb` rail, a `radeon` card by
  its PCI bus. A running game's GPU counts each DRM client once (dup'd
  descriptors are one client) and a little iGPU work does not outvote a card
  that publishes no fdinfo. A runtime-suspended NVIDIA card is never asked
  through NVML (which would wake it); NVML is initialised without attaching
  to every GPU, and a failed load is tried again after a minute.
- **Hybrid graphics.** `hardware::offload_for` decides whether games need
  render offload (the games' GPU drives no output while another does) and by
  which switch: `__NV_PRIME_RENDER_OFFLOAD=1 __GLX_VENDOR_LIBRARY_NAME=nvidia`
  for NVIDIA's driver (`DRI_PRIME=1` there gives zink, OpenGL on NVIDIA's
  Vulkan), `DRI_PRIME=pci-…` for Mesa. DXVK and VKD3D-Proton pick the
  discrete GPU themselves; a native game does not, OpenGL or Vulkan
  (SuperTuxKart's Vulkan renderer took the HD 630, listed first, until the
  Optimus layer filter put the GTX first). A native game started by the Steam
  client needs `prime-run %command%` in its launch options; the hybrid health
  check says so.
- **Gamescope composites where the display is.** Told to composite on a
  discrete GPU that drives no output (`--prefer-vk-device`), nested Gamescope
  shows no window; without it, it composites on the display's GPU while the
  game inside still renders on the discrete one. Big Game Mode does not pass it.
  The offload variables go to the game after `--`, not to Gamescope. With no
  output size nested Gamescope offers the game 1280×720, so Big Game Mode
  passes the main screen's size when nothing else sets one. On the lab
  laptop Gamescope raised an offloaded SuperTuxKart from 63 to 90 FPS (the
  GTX 64 → 91 % busy: without it each frame waits on Xwayland and KWin to
  reach the HD 630) with worse pacing, and its Wayland backend ended at
  Shadow of the Tomb Raider's hand-over from its launcher to the game (xdg
  protocol error under KWin), 2 of 2.
- **NVIDIA.** Any Vulkan program opens every GPU just to enumerate them, so a
  card a process only enumerated is filtered out with NVML's list of
  processes holding a graphics context. A runtime-suspended discrete GPU is
  reported asleep and never queried, so the panel cannot keep it awake. The
  GTX 1050 Ti Mobile reports no board power. On it, OptiScaler's frame
  generation in Shadow of the Tomb Raider raised Xid 69 and 31, and Xid 32
  with Wine FSR on as well; FSR 3.1 upscaling alone did not.
- **Power.** On BigLinux, `power-profiles-daemon-biglinux-cpufreq` maps
  performance → `performance`, balanced → `schedutil`, power-saver →
  `conservative` on every profile change, which is why the Booster leaves
  the governor to power-profiles-daemon where it runs. The Booster plans
  once, at Turbo on; there is no UPower watch, and a profile's
  `performance_mode` is decided by the power source when it is created.
- **Tested on:** Ryzen 7 5700G with Radeon RX 9060 XT and Radeon Vega
  (kernel 7.2, Mesa 26.2, KDE Plasma Wayland), and a laptop with a Core
  i7-7700HQ, Intel HD 630 and GeForce GTX 1050 Ti (NVIDIA 580), with
  falcond 2.0.2 and 2.0.14, power-profiles-daemon 0.30, scx 1.1.3,
  Gamescope 3.16.28, MangoHud 0.8.4, vkBasalt 0.3.2.10 and lsfg-vk 1.0.0
  and 2.0.0 (its configuration format; frame generation in a game with 2.0.0
  not yet). Not validated on real hardware: RDNA 3, RTX, Intel Arc, battery power, X11, 3D V-Cache, VRR and
  HDR in games, a Vulkan or anti-cheat game with AI Graphics, the presented
  frames of lsfg-vk.
