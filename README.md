<div align="center">

<img src="usr/share/icons/hicolor/scalable/apps/com.biglinux.BiGameMode.svg" width="120" alt="Big Game Mode icon">

# Big Game Mode

**One switch that gives every game on BigLinux its own performance profile, and gives everything back when you stop playing.**

[![Version](https://img.shields.io/badge/version-3.1.3-6c5ce7?style=for-the-badge)](https://github.com/biglinux/bigamemode/releases)
[![Build](https://img.shields.io/github/actions/workflow/status/biglinux/bigamemode/build-package.yml?branch=main&style=for-the-badge)](https://github.com/biglinux/bigamemode/actions/workflows/build-package.yml)
[![License](https://img.shields.io/badge/license-GPL--3.0--or--later-2ea44f?style=for-the-badge)](LICENSE)
[![Languages](https://img.shields.io/badge/languages-29-f39c12?style=for-the-badge)](#-languages)

[📦 Install](#-install) ·
[🚀 Use](#-use) ·
[📸 Tour](#-tour) ·
[🧩 Features](#-features) ·
[🆕 What's new](#-whats-new-in-313) ·
[🩺 Help](#-help) ·
[🔐 Security](#-security) ·
[🔨 Development](#-development) ·
[💜 Credits](#-credits)

<br>

<picture>
  <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/home-light.png">
  <img src="docs/screenshots/home.png" width="860" alt="Big Game Mode's Home page: the Turbo card with its three presets and Back to normal, and the Now card">
</picture>

</div>

## ✨ What you get

- ⚡ **Turbo:** one button. Each game gets its profile when it starts, and the
  system goes back to how it was when the game closes.
- 🎯 **Three presets in plain words:** *Performance*, *Quiet* or *Visual quality*.
- 📚 **Your whole library in one place:** Steam, Heroic, Lutris, Faugus and the
  application menu, with each game's Linux rating, anti-cheat status and players.
- 🧠 **AI Graphics:** FSR, XeSS and DLSS through OptiScaler, installed with a
  verified backup and a way back.
- 📈 **Live telemetry:** processor, memory, disks, network and every graphics card.
- 🔎 **Evidence:** Optimization shows what is really in effect, and
  *Measure in this game* tells you whether a change helped.
- 💥 **Crash watch:** a game that crashes is told from one you closed, with what
  was in it at the time.

> [!NOTE]
> One rule runs through the project: **nothing is offered that the machine
> cannot do, and nothing is called an improvement without a measurement.**
> There is no "apply all". A DNS server is never changed, and a program is never
> paused or closed, unless you ask.

## 📊 At a glance

| | |
|---|---|
| 🏷️ **Version** | 3.1.3 |
| 🐧 **Systems** | BigLinux, BigCommunity, Manjaro and Arch Linux, with systemd |
| 🧮 **Processors** | any x86-64, from an AMD Opteron of 2003 to current ones |
| 🎨 **Graphics cards** | AMD, NVIDIA and Intel, hybrid laptops included |
| 🎮 **Launchers** | Steam (Proton too), Heroic (Epic, GOG, Amazon), Lutris, Faugus and the application menu, native or Flatpak |
| 🌍 **Languages** | 29, following the system's |
| 🦀 **Built with** | Rust, GTK 4 and libadwaita |
| ⚙️ **Performance engine** | [falcond](https://git.pika-os.com/general-packages/falcond) |
| ✅ **Automated tests** | more than 1,300, run on every change |
| 📄 **License** | GPL-3.0-or-later |

## 📦 Install

### 🟢 BigLinux and BigCommunity

```bash
sudo pacman -Syu bigame-mode falcond falcond-profiles
```

The repository can be a few versions behind this page. For the newest one, use
the release below. If Feral GameMode is installed, this command stops:
[remove it first](#-falcond-the-performance-engine).

### ⬇️ The package from the release

1. Download `bigame-mode-3.1.3-1-x86_64.pkg.tar.zst` and its `.sha256` file from
   [the 3.1.3 release](https://github.com/biglinux/bigamemode/releases/tag/v3.1.3).
2. Check the file and install it, in the folder it was saved to:

   ```bash
   sha256sum -c bigame-mode-3.1.3-1-x86_64.pkg.tar.zst.sha256 &&
     sudo pacman -U ./bigame-mode-3.1.3-1-x86_64.pkg.tar.zst
   ```

### 🔧 From source, on any Arch-based system

The official repositories (`core`, `extra`, `multilib`) have everything the build
needs.

```bash
sudo pacman -S --needed base-devel git
git clone https://github.com/biglinux/bigamemode.git
cd bigamemode/pkgbuild
makepkg -si
```

`makepkg` installs what the build needs, builds `main` from GitHub, runs the tests
and installs the package.

To build another copy of the code (a branch, or a checkout you changed and
committed), name it in `BIGAME_SOURCE`. The recipe itself is not edited:

```bash
cd bigamemode/pkgbuild
BIGAME_SOURCE="git+file://$(cd .. && pwd)#branch=$(git branch --show-current)" makepkg -si
```

### 🦅 falcond, the performance engine

Without falcond, Turbo applies only the general settings. On BigLinux and
BigCommunity it is in the repository; on Arch it comes from the AUR.

```bash
sudo pacman -S --needed falcond falcond-profiles
```

- **Feral GameMode is installed.** falcond's package conflicts with it, and
  pacman's question to remove it answers *no* by default, which stops the
  install. Remove it in the same command:
  `sudo pacman -Rns gamemode && sudo pacman -S --needed falcond falcond-profiles`
  (`lib32-gamemode` or `gamemode-git` too, when they are there). A Steam launch
  option that still calls `gamemoderun` then stops that game from starting. The
  support report (`bigame-ui --diagnostics`) names it under *Conflicts*.
- **`target not found: falcond` on BigLinux or BigCommunity.** The package lists
  are old, or `[biglinux-stable]` in `/etc/pacman.conf` reads from a mirror that
  lacks it. Run `sudo pacman -Syu`. If it is still missing, check that section's
  `Server` line: `https://repo.biglinux.com.br/stable/$arch` carries falcond.

Optimization shows the command that fits your system.

### 📋 Requirements

`pacman` installs these with the package:

| Package | Why |
|---|---|
| `gtk4` 4.14+, `libadwaita` 1.7+, `glib2`, `cairo`, `gdk-pixbuf2`, `graphene`, `pango`, `hicolor-icon-theme` | the interface |
| `glibc`, `libgcc` | what both programs link against |
| `dbus`, `polkit`, `systemd` | the privileged helper: a system-bus service started by systemd, every method authorized by Polkit; the journal for Logs |
| `curl`, `libarchive` | downloading and unpacking OptiScaler (AI Graphics); game information (HTTPS only) |
| `hwdata`, `libdrm` | graphics card names |
| `iputils`, `iproute2` | network latency (Telemetry) and queue discipline (Network and apps) |

To build: `git`, `rust` (1.88 or newer), `gettext`. To run every test: `sqlite`.

### 🧰 Optional packages

Each one unlocks features. Without it, the feature says it is unavailable and how
to install it.

| Package | Unlocks | Where it comes from |
|---|---|---|
| `falcond`, `falcond-profiles` | per-game performance profiles, and ready-made ones for known games | BigLinux repository |
| `power-profiles-daemon` | the power profile games run with (falcond asks for it) | `extra` |
| `scx-scheds`, `scx-tools` | the sched-ext CPU schedulers falcond switches to per game | `extra` |
| `gamescope` | Gamescope per game and in presets | `extra` |
| `mangohud`, `lib32-mangohud` | the overlay, its frame cap, and *Measure in this game* (32-bit games need the `lib32` one) | `extra`, `multilib` |
| `vkbasalt` | CAS sharpening and the Nara Linux look | BigLinux repository |
| `lsfg-vk` | frame generation with your own `Lossless.dll` | BigLinux repository |
| `nvidia-utils` | GPU telemetry on NVIDIA cards (NVML) | `extra` |
| `nvidia-prime` | `prime-run`, to send games to the NVIDIA card of a hybrid laptop | `extra` |
| `networkmanager` | applying a DNS server from the DNS comparison | `extra` |
| `ntsync-autoload` | loading the NTSync driver at boot for Proton/Wine | `extra` |
| `libkscreen` (KDE Plasma) or `xorg-xrandr` | the screen's refresh rate (the Quiet preset's cap) and whether adaptive sync is off | `extra` |
| `steam`, `heroic-games-launcher`, `lutris`, `faugus-launcher` | the games of each launcher in the library | `multilib`, `extra`; Heroic: `extra` on Manjaro, the AUR on Arch; Faugus: BigLinux repository |
| `flatpak` | games, Heroic and Steam installed as Flatpaks | `extra` |
| `gnome-shell-extension-appindicator` | the tray icon on GNOME | `extra` |
| `vulkan-tools` or `mesa-utils` | the graphics driver's version in the support report | `extra` |

On Arch, the packages marked "BigLinux repository" come from the AUR.

### 🔄 Upgrade

Install the new version over the old one. Settings, profiles, game information
and the backups of AI Graphics are kept. A Big Game Mode open in the tray gives
way to the new version the next time you open it.

### 🧹 Uninstall

1. Turn Turbo off. If you chose a DNS server in the application, press **Restore
   previous** in Optimization, **Network and apps**.
2. Close your games and put back the ones AI Graphics changed. Without this step,
   their OptiScaler files stay in the games' folders. Use Settings, Advanced,
   **Restore every game's graphics**, or a terminal:

   ```bash
   bigame-ui --restore-all-graphics
   ```

3. Remove the package:

   ```bash
   sudo pacman -Rns bigame-mode
   ```

falcond is handed back as it was before Big Game Mode took charge. What you chose
for your games stays: launch options in Steam, Heroic and Lutris, lsfg-vk
entries, MangoHud and vkBasalt styles, falcond's profiles, and the backups in
`~/.local/state/bigame-mode/graphics`.

## 🚀 Use

1. Open **Big Game Mode** from the application menu.
2. Under **What do you want?**, choose *Performance*, *Quiet* or *Visual quality*.
3. Press the **Turbo** button. It asks for no password; saving a game's profile does.
4. Open your game as usual, from Steam, Heroic, Lutris or the **Games** page.
5. Look at the **Now** card: it shows the game, its profile and what it really got.

**Back to normal** turns Turbo off and resets the preset and Tuning. It leaves
each game's profile and AI Graphics as they are: undo those from the game's menu.

| I want to… | Where |
|---|---|
| 🎮 set one game its own way | **Games**, the game's menu, **Create with Wizard**, or **Edit profile** when it has one |
| 🧠 use FSR 4, XeSS or DLSS in a game | **Games**, the game's menu, **AI Graphics** |
| 📏 know whether Turbo helps a game | **Games**, the game's menu, **Measure in this game** (games Big Game Mode starts itself, not Steam's) |
| 🩺 see what my computer is missing | **Optimization** |
| 📈 watch temperatures and load | **Telemetry** |
| 💥 find out why a game closed | **Records**, **Games that crashed** |
| 🔧 see every option | **Settings**, **Advanced**, **Show advanced options** |

### ⌨️ In a terminal

| Command | What it does |
|---|---|
| `bigame-ui` | opens the window |
| `bigame-ui --background` | starts in the tray |
| `bigame-ui --diagnostics` | prints the support report (`--network` adds the DNS measurements) |
| `bigame-ui --restore-all-graphics` | puts back every game AI Graphics changed |
| `bigame-ui --version`, `bigame-ui --help` | the version, and the options |

### 📁 Where your data is

| Where | What is kept |
|---|---|
| `~/.config/bigame-mode/settings.toml` | the application's settings |
| `~/.local/state/bigame-mode/` | the last Turbo report, crashes, AI Graphics backups, launcher backups |
| `~/.cache/bigame-mode/game-info/` | game information, for offline use |
| `/etc/falcond/` | falcond's configuration and, in `profiles/user/`, your profiles, written by the helper (a falcond built without BigLinux's options reads them in `/usr/share/falcond/profiles/user/` instead) |

## 📸 Tour

### 🏠 Home

- **Turbo** is the master switch. The disc fills as each part of Turbo is
  really applied, and the line under it says which; the machine is named
  under it (processor and the GPU games render on).
- **What do you want?** *Performance*, *Quiet* or *Visual quality*, chosen before or
  while Turbo is on (see [Turbo and presets](#-turbo-and-presets)).
- **Back to normal** turns Turbo off, brings the choice back to Performance and
  every setting shown in Tuning to its default, after copying the files that
  change to `~/.local/state/bigame-mode/before-restore/`. Your games are not
  touched.
- **Now** shows the game being played with its cover, launcher, runtime
  (Proton version or native) and graphics API, how long it has run, its tags,
  and one flag per feature as Big Game Mode reads it from the running game:
  the profile, scheduler, power profile, Gamescope, upscaling, frame
  generation, MangoHud, vkBasalt and the frame cap. **Create profile** appears
  when the game has none; **View the Turbo report** opens it in Records. With
  no game, it says what Turbo is doing and where to start one.
- In advanced mode, **Live readings** follow: CPU clock, GPU load, latency.

### 🎮 Games

<img src="docs/screenshots/games.png" width="860" alt="Games: the library, each game with its launcher, rating, anti-cheat status and players">

Every installed game, from every launcher, with its cover, its profile (a
green dot is yours, a blue one ships with falcond), its compatibility tag,
anti-cheat tag and players. Search by name, filter by launcher and by
whether it has a profile; in advanced mode, filter by compatibility and
anti-cheat status and sort by name, rating or players.

<img src="docs/screenshots/games-other-launchers.png" width="860" alt="Heroic's games with their ProtonDB ratings and Steam players">

A game's menu has **Launch (Turbo)**, **Create with Wizard** or **Edit profile**,
**AI Graphics** and, for games that start without a launcher, **Measure in this
game**. Its page starts with **Game Compatibility**:
Linux compatibility, anti-cheat and Steam activity, each with its source,
its age and a link. The profile's sections follow:

<table>
<tr>
<td width="50%"><img src="docs/screenshots/game.png" alt="A Steam game's page: ProtonDB, anti-cheat and Steam activity"></td>
<td width="50%"><img src="docs/screenshots/game-other-launcher.png" alt="A Heroic game's page: its Steam version's rating and players"></td>
</tr>
<tr>
<td align="center">A Steam game</td>
<td align="center">A Heroic game, said of its Steam version</td>
</tr>
</table>

### 🩺 Optimization

<img src="docs/screenshots/optimization.png" width="860" alt="Optimization, Overview: the machine at a glance and the recommendations">

- **Overview**: a line on how the machine stands, a chip per item (Turbo,
  falcond, profile, power, scheduler, GPU, Gamescope, upscaling, frame
  generation), and the **Recommendations** for this machine's own hardware
  and packages (falcond and its profiles, sched-ext, 3D V-Cache, adaptive
  sync, Resizable BAR, NTSync, hybrid graphics, VRAM protection, 32-bit
  MangoHud, a game library on a hard disk and more), each with its state, the
  command to copy or a button to the page that fixes it, and the checks that
  passed. What only a measurement can tell is said as that.
- **Tuning** (advanced): the general configuration every game gets.
- **Details** (advanced): what is really in force for the game, item by item.
- **Network and apps**: the connection, a DNS comparison, the programs
  competing for the CPU, and Steam launch options that call a missing
  program.

<table>
<tr>
<td width="50%"><img src="docs/screenshots/tuning.png" alt="Tuning: performance, Gamescope, image quality and frame generation"></td>
<td width="50%"><img src="docs/screenshots/details.png" alt="Details: performance and the video pipeline, with the evidence"></td>
</tr>
<tr>
<td align="center"><b>Tuning</b>: what the machine cannot do is shown as such</td>
<td align="center"><b>Details</b>: what is in effect, with the evidence</td>
</tr>
<tr>
<td><img src="docs/screenshots/network-and-apps.png" alt="Network and apps: the connection, DNS and background load"></td>
<td><img src="docs/screenshots/ai-graphics.png" alt="AI Graphics: the verdict for a game and what to do"></td>
</tr>
<tr>
<td align="center"><b>Network and apps</b>: nothing changes unless you ask</td>
<td align="center"><b>AI Graphics</b>, from a game's menu: the verdict first</td>
</tr>
</table>

### 📈 Telemetry

<img src="docs/screenshots/telemetry.png" width="860" alt="Telemetry: processor, memory, disks, network and every GPU">

Once a second: the processor (load, the fastest core's clock and the
average, temperature), memory and swap, the disks, the network (latency,
received and sent) and every GPU (load, temperature, clock, video memory,
power, and which one renders the game), each with a chart of the last
minute. A reading the driver does not publish says so. Nothing is read while
a game has the screen.

### 🧾 Records

<table>
<tr>
<td width="50%"><img src="docs/screenshots/records.png" alt="Records, Reports: the last Turbo report"></td>
<td width="50%"><img src="docs/screenshots/crashes.png" alt="Records, Games that crashed"></td>
</tr>
</table>

- **Reports**: the last Turbo report (applied and verified, managed per
  game, skipped, not available, conflicts avoided, failed) with what is in
  force right now, and the **support report** to paste into a forum or an
  issue (user name, home folder, host name and public addresses removed).
- **Games that crashed**: each game that closed with an error, when, what
  showed it (the game's own crash report, a crash reporter, how the kernel
  says it ended, systemd-coredump), what the game said, and what else was in
  it (vkBasalt, FSR 4, Wine FSR, MangoHud, lsfg-vk, OptiScaler, Gamescope).
- **Logs** (advanced): falcond, the helper, power-profiles-daemon,
  scx_loader, Gamescope, the GPU drivers and, from Steam games' output,
  Proton/Wine, MangoHud, vkBasalt, lsfg-vk and OptiScaler, filtered by source.

### 🔧 Settings

<table>
<tr>
<td width="50%"><img src="docs/screenshots/settings.png" alt="Settings: theme, background start, notifications"></td>
<td width="50%"><img src="docs/screenshots/settings-game-info.png" alt="Settings, Game Information: switches and each source's state"></td>
</tr>
</table>

The Default or Gamer theme, light, dark or the system's; starting in the
background at login; handing falcond back as it was; notifications; **Game
Information** (each source on or off, when it last answered, refresh or clear
what was downloaded); and the advanced options.

<div align="center"><img src="docs/screenshots/about.png" width="560" alt="The About window of Big Game Mode"></div>

## 🧩 Features

### ⚡ Turbo and presets

Turbo is the master switch. Off, Big Game Mode leaves every game alone. On,
falcond applies each game's profile (power profile, sched-ext CPU scheduler,
3D V-Cache mode, idle inhibition) and restores everything when the game
closes.

Before switching it on, choose what games should favor:

| Preset | What it does |
|---|---|
| **Performance** | Nothing added: Tuning as it is, no frame cap |
| **Quiet** | A frame cap that fits the screen (the refresh rate up to 75 Hz, half of it above: 80 on 160 Hz), through DXVK and VKD3D-Proton in Proton games and MangoHud in native games Big Game Mode starts; games that generate frames are left uncapped |
| **Visual quality** | vkBasalt CAS sharpening (from Big Game Mode's own CAS-only file) and FSR 4 where the GPU has it; no cap |

A preset lives only in the running session (the user's systemd manager, never
`environment.d`) and leaves with Turbo, even when falcond stops on its own. Your
own `DXVK_CONFIG` and FSR 4 variables are kept and given back. Visual quality's
vkBasalt, like Tuning's, reaches games only.

### 🎮 Per-game profiles

Games from **Steam**, **Heroic**, **Lutris** and the application menu, native
or Flatpak: only the ones really installed. When an unknown game starts with
Turbo on, a notification offers to create its profile with a wizard that
explains every option. A profile has the same sections as Tuning, each option
starting at "General configuration". What a game needs reaches it where it can:
through **Launch (Turbo)**, Steam's launch options, or the game's settings in
Heroic. It is written with the launcher closed, touching only what Big Game Mode
added.

### 🚀 Launch settings: Gamescope, MangoHud, vkBasalt, frame generation

**Tuning** holds the configuration every game shares:

- system performance through falcond (scheduler, V-Cache, profiles);
- **Gamescope** with sizes picked from standard resolutions and the main
  screen's;
- **Wine FSR** and **vkBasalt** (CAS or the Nara Linux look). vkBasalt
  reaches games only (those Steam or Big Game Mode starts), through a Vulkan
  layer for games, never the rest of the session: a local AI or any other
  Vulkan program does not load it;
- **frame generation** with [lsfg-vk](https://github.com/PancakeTAS/lsfg-vk)
  (1.x and 2.x, with your own `Lossless.dll`, never shipped or downloaded);
- the **MangoHud** overlay, with Steam Deck–like styles.

Two technologies that do the same job never run in series: enabling one while
the other is on asks which to keep. What the machine cannot do is shown as
**Not supported** or **Not installed**, with the command that fixes it, never as
a broken control.

### 🧠 AI Graphics (OptiScaler)

AI Graphics analyzes the game that really runs (following launcher stubs to
the real executable): its graphics API, the DLSS/XeSS/FSR it ships as a DLL or
builds into the executable, proxy DLLs, anti-cheat and the GPU it renders on.
It shows the verdict first, then why, and what to set in the game's own menu.
Only **Apply** changes anything. It installs
[OptiScaler](https://github.com/optiscaler/OptiScaler) from the official
release (HTTPS, pinned SHA-256) with a verified backup, or raises FSR 3.1 to
FSR 4 through Proton. **Check Again**, **Restore** and **Diagnose** are always
there, and **Repair** when an installed file is missing or was changed. Games
with anti-cheat are never touched.

### 📏 Measure in this game

Answers whether Turbo is worth keeping on in one game. The game starts several
times, by turns with Turbo off and with Turbo on, and you go to the same scene
each time. The answer is one sentence for the preset you chose: smoothness for
Performance, the graphics card's power for Quiet, the cost in frames for Visual
quality. It says whether falcond confirmed the game's profile, offers to switch
Turbo when the runs say the opposite of how it is, and otherwise leaves Turbo as
it was.

A difference counts only when it exceeds the spread between runs of the same
kind and passes Welch's t-test. It is offered for games Big Game Mode starts
itself: Steam and other launchers give it no process to end. Method and results:
[docs/BENCHMARKS.md](docs/BENCHMARKS.md).

### 💥 Crash watch

A game that closes is told from a game that crashed by what it leaves, and
only what was left while it ran. The notice names what was in the game
besides the game itself, read from the game while it ran, never from
settings; **Leave them out of this game** keeps vkBasalt, FSR 4 and Wine FSR
out of that one game from its next start, written where its launcher reads
it. Every crash is kept in Records.

### 🔔 Tray

Closing the window keeps Big Game Mode in the tray, with Turbo, the presets and
**Open** a click away. On GNOME the tray needs an AppIndicator extension.

## 🎯 Game information

Three questions, each answered by the source that can answer it, and each
said with that source, its age and a link to it:

| Question | Source | How it is asked | Kept |
|---|---|---|---|
| *Does it run well on Linux?* | [ProtonDB](https://www.protondb.com)'s rating (Platinum, Gold, Silver, Bronze, Borked); **Native** when Steam lists a Linux build, or when the copy installed is one | `protondb.com/api/v1/reports/summaries/<appid>.json`; Steam's own data on this computer | 24 hours |
| *Does its anti-cheat allow online play?* | The community list [Are We Anti-Cheat Yet?](https://areweanticheatyet.com) (Supported, Running, Planned, Broken, Denied) | its `games.json`, once for the whole library, with `ETag` | 12 hours |
| *How many play it?* | Steam's own counts and its Most Played chart | `ISteamUserStats/GetNumberOfCurrentPlayers`, `ISteamChartsService/GetGamesByConcurrentPlayers` | 15 minutes |

### 🔀 Games from other launchers

- A Heroic, Lutris or Faugus game that is a Linux build is **Native**: it runs here
  without Proton or Wine.
- A Windows build is looked for on Steam's store
  (`store.steampowered.com/api/storesearch`) by its title. Only the same title is
  taken, or one that differs by an edition's name ("Ultimate Edition", "Game of the
  Year Edition"). Case, punctuation and marks such as ™ do not count.
- *Control* is matched to *CONTROL Ultimate Edition*, never to the sequel *CONTROL
  Resonant*, a DLC or a soundtrack.
- What ProtonDB, the list and Steam say is said to be the Steam version's: the tag's
  tooltip, its popover and the game's page name that version.
- A title with no such match shows nothing rather than a guess.

### 🤝 Privacy and courtesy

- Only a game's public Steam number, or, for another launcher's Windows game,
  its title, is sent. Never your Steam account, your list of games to anyone
  else, or anything about this computer.
- Nothing is asked while a game runs, nor while the library is not on
  screen. A pass asks only for what aged past its source's limit, a few at a
  time; a store search is kept a month when found and a week when not.
- A source that fails or asks to wait (`Retry-After`) is left alone, longer
  each time, with jitter.
- SteamDB is never read: it forbids automated access. The game's page links
  to it.
- What was learnt is kept in `~/.cache/bigame-mode/game-info/`, so the
  library works offline and opens at once. Settings → Game Information turns
  any of it off, shows when each source last answered, and clears it.

## 🆕 What's new in 3.1.3

**A change that fails halfway leaves your settings as they were.**

- ⚡ **Turbo** switched on while an earlier one is still being cleaned up stays
  whole.
- 📊 **MangoHud** refused by one launcher is put back as it was in the others.
- 🎞️ **Frame generation:** a profile that was set aside is kept when lsfg-vk's
  file cannot be written.
- 🧠 **FSR 4:** a renamed game whose first save fails still has the upgrade in its
  Steam launch options when you save again.
- 👥 **Game information:** a player count Steam refuses is asked for once an hour.
- 🎨 **Graphics cards:** an AMD card is named by its exact model on every page. A
  Radeon RX 9060 XT was shown as an RX 9050.

Versions since 2.1.0 are in the [changelog](CHANGELOG.md).

## 🩺 Help

| Symptom | What to do |
|---|---|
| Games seem stuck at 60 FPS | Before 2.4.0, *Locked 60 FPS* and *Enhanced graphics* capped every game at 60. Choose **Performance**, then reopen Steam: it keeps the environment it was opened with |
| Stutter in big games that no setting fixes | Optimization → Overview says when the game library is on a hard disk or adaptive sync is off: move the games to an SSD, turn adaptive sync on |
| I can't find Tuning, Details or Logs | They are tabs of Optimization and Records, shown in advanced mode: Settings → Advanced → **Show advanced options** |
| Games get no performance profile | Install `falcond`: without it Turbo applies only the general settings. Optimization → Overview names anything else missing |
| A game does not get its profile | Optimization → Details shows whether falcond applies it and why not; falcond 2.0.3 or newer is needed for games that rename their main thread (Cyberpunk 2077) |
| A preset does not reach Steam's games | Steam keeps the settings it was opened with: use **Reopen Steam** in the notice |
| A frame generation option is disabled | lsfg-vk is not installed or your `Lossless.dll` is not usable by it; the row says which |
| AI Graphics left a game broken | Games → the game's menu → **Restore the game's graphics**, or AI Graphics → **Repair** |
| No tray icon on GNOME | Install and enable an AppIndicator extension |
| "falcond is not compatible with this processor" | The installed falcond was built for a newer x86-64 level than this processor's (falcond 2.0.14 built for x86-64-v3 stops with SIGILL without AVX2/BMI2). Turbo still comes on with the general settings; per-game profiles need a falcond built for the x86-64 baseline. Turning Turbo off and on again does not help. [CPU compatibility](docs/CPU-COMPATIBILITY.md) |
| A game's tag says "Denied" or "Broken" | Its anti-cheat refuses Linux or does not work there, as players report it: online play will not work, whatever Big Game Mode or Proton does. Open the tag for the source |
| A game shows no rating | Nobody has reported on it yet; or, for a Heroic, Lutris or Faugus game, Steam's store has no game with exactly its title; or Big Game Mode has not been able to ask: its popover and Settings → Game Information say which |
| A Heroic or Lutris game shows another game's rating | The Steam version is taken only when its name is the title (an edition's name aside); if one is still wrong, report it with the two names |
| A game closed by itself | Big Game Mode says so when the game left a sign of a crash, with what was in it: **Leave them out of this game** for a while tells whether vkBasalt or FSR 4 had a part in it. A crash with nothing added is the game's, its drivers' or the system's |
| Something else | Records → Reports → **Support report**, or `bigame-ui --diagnostics`, and Records → **Logs** |

## 💡 How it works

- **falcond owns system performance.** It recognizes a game by its process
  name, applies the profile and restores everything when the game closes. Big
  Game Mode switches falcond on and off (Turbo) and writes the profiles it reads.
- **Every setting has one owner.** Big Game Mode never applies itself what
  falcond or power-profiles-daemon already apply. Feral GameMode is not used:
  both would fight over the same settings.
- **A Steam game is started by Steam,** out of Big Game Mode's reach. What its
  profile asks for goes into the game's launch options, written with Steam
  closed, on every account; only the part Big Game Mode wrote is ever changed
  or removed.
- **AI Graphics detects what a game really uses** from the executable's import
  table, not DLL names, and records tested combinations that crash in its game
  list. Every install is a transaction: verified backup, journal, atomic swap
  and verification; an interrupted install is undone at the next start.
- Big Game Mode **never redistributes third-party binaries** and never downloads
  or replaces NVIDIA DLLs.

More in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## 🔐 Security

```text
┌─────────────────────────┐  D-Bus (system bus) ┌─────────────────────────┐
│ bigame-ui      (user)   │ ──────────────────▶ │ bigame-daemon   (root)  │
│ GTK4 + libadwaita, tray │   every call goes   │ validates every argu-   │
│ AI Graphics, measure-   │   through Polkit    │ ment; falcond profiles  │
│ ments, logs             │                     │ and config, Turbo, sysfs│
└───────────┬─────────────┘                     └───────────┬─────────────┘
            │ reads the state                               ▼
            └──────────────────────────────▶ falcond ──▶ scx_loader,
                                             (profiles)  power-profiles-daemon
```

- **The interface never runs as root.** Only a small helper on the system bus
  is privileged, confined by systemd (`ProtectSystem=strict`, `/run` and `/sys`
  read-only except the CPU frequency and device attributes it sets, one
  capability, memory and task limits).
- **Every privileged method is authorized by Polkit first** (without Polkit,
  access is denied) and every argument is validated on the root side.
- **Narrow, atomic writes** to one known place each, never through a path the
  caller builds. A save cannot add or change a profile's
  `start_script`/`stop_script`.
- **No command goes through a shell**; downloads are HTTPS-only with a pinned
  SHA-256 and a checked archive listing.

Details in [docs/SECURITY.md](docs/SECURITY.md).

## 💻 Compatibility

| | |
|---|---|
| **System** | BigLinux and other Arch/Manjaro systems with systemd. falcond 2.0.3 or newer is recommended |
| **CPU** | Any x86-64 processor: the package is built for the x86-64 baseline, and CI runs it on emulated processors from an AMD Opteron (2003) to current ones. falcond has to be built the same way ([CPU compatibility](docs/CPU-COMPATIBILITY.md)) |
| **Desktop** | Tested on KDE Plasma (Wayland); X11 sessions are supported but less tested |
| **Games** | Steam (including Proton), Heroic (Epic, GOG, Amazon, sideloaded), Lutris, Faugus and native games from the menu, native or Flatpak |
| **GPUs** | AMD, NVIDIA and Intel, including hybrid laptops (the GPU a game renders on is identified, with PRIME offload) |
| **Tested on** | Ryzen 7 5700G with Radeon RX 9060 XT (RDNA 4) and Radeon Vega; a hybrid laptop with Intel HD 630 and GeForce GTX 1050 Ti (NVIDIA 580); a virtual machine with a stock BigLinux |
| **Detected, not yet tested on real hardware** | RDNA 3, RTX, Intel Arc, hybrid CPUs, 3D V-Cache, laptops on battery, VRR and HDR. There, Big Game Mode offers only what it detects as supported |

## 🏁 Benchmarks

Highlights (each a session of alternated runs with a Welch's t-test verdict):

| Measured | Result |
|---|---|
| Shadow of the Tomb Raider, 3440×1440, RX 9060 XT: OptiScaler FSR vs native TAA | **+10.1 %** (89.8 → 98.8 FPS); the game's own XeSS +4.9 % |
| Same game, GTX 1050 Ti laptop: OptiScaler FSR 3.1 vs the game's XeSS Quality | **+20.1 %** (24.2 → 29.0 FPS) |
| SuperTuxKart on the hybrid laptop: PRIME offload vs the integrated GPU | **4.7×** (13.0 → 61.2 FPS) |
| A 60 FPS cap (Locked 60, now Quiet), SuperTuxKart | 455 → 60 FPS, GPU power 53 → **31 W** |
| GPU DPM level pinned to `high` | 7.5–8.3 % **slower**, so Big Game Mode never forces it |
| Power profile, governor, sched-ext schedulers | no measurable change in GPU-bound games |

Method and every result: [docs/BENCHMARKS.md](docs/BENCHMARKS.md). Each
session's report and metrics are in `bigame-engine/benchmarks/`; the raw
captures are at the tag `benchmarks-raw-data`.

## 🌍 Languages

Big Game Mode is written in English and translated into **29 languages**:
Bulgarian, Simplified Chinese, Traditional Chinese, Croatian, Czech, Danish,
Dutch, Estonian, Finnish, French, German, Greek, Hebrew, Hungarian, Icelandic,
Italian, Japanese, Korean, Norwegian Bokmål, Polish, Portuguese, Brazilian
Portuguese, Romanian, Russian, Slovak, Spanish, Swedish, Turkish and Ukrainian.
It follows the system language. Brazilian Portuguese is complete; in the other
languages about 7% of the texts, the newest ones, still appear in English. The
catalogs are in [`locale/`](locale); corrections and new languages are welcome.

## 🔨 Development

Requires Rust 1.88 or newer, GTK 4.14+, libadwaita 1.7+,
`glib-compile-resources` (glib2) and, for the catalogs, gettext.

```bash
cd bigame-engine
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets --all-features -- -D warnings -A clippy::assert_is_empty
./target/debug/bigame-ui
./target/debug/bigame-ui --diagnostics
```

| Crate | Role |
|---|---|
| `bigame-core` | all the logic, no interface: detection, profiles, Turbo, AI Graphics, telemetry, measurements |
| `bigame-ui` | the GTK4/libadwaita application and the tray icon |
| `bigame-daemon` | the root helper on D-Bus, authorized by Polkit |
| `xtask` | development tasks; not installed |

- The Clippy command needs Clippy 1.99 or newer: older ones do not know every
  lint it names.
- Without the package installed the interface runs, but what needs root
  (profiles, Turbo, falcond's configuration) is unavailable.
- `cargo xtask` lists the development tasks, all in Rust: the translation
  template, the package's checks, benchmark sessions, and
  `cargo xtask authorization target/debug/bigame-daemon`, which checks that
  the helper refuses every privileged method when Polkit is unreachable or
  says no.
- `bigame-core/examples/` holds command-line tools: detection (`detect`,
  `library`, `running`, `health`), AI Graphics (`graphics_scan`,
  `graphics_plan`, `graphics_apply`, `graphics_status`,
  `graphics_capabilities`, `graphics_diagnose`, `graphics_native`), Turbo and
  Booster (`turbo`, `turbo_preset`, `booster_run`, `measure`), falcond control
  (`falcond_control`), the launch command (`launch_plan`), a game started
  through its launcher (`launch_through`), a game's settings in Heroic
  (`heroic_apply`), a game's Gamescope in Steam's launch options
  (`steam_gamescope`), the vkBasalt look (`vkbasalt_style`), lsfg-vk (`lsfg`)
  and benchmark reports (`bench_report`, `bench_native_report`). Run them with
  `cargo run -p bigame-core --example <name>`.

### 🌍 Translations

Every visible text goes through `i18n`/`ni18n` in the interface and `N_` in
`bigame-core`. After changing texts:

```bash
(cd bigame-engine && cargo xtask strings)   # updates locale/bigame-mode.pot
for po in locale/*.po; do
    msgmerge -U --no-wrap --no-fuzzy-matching "$po" locale/bigame-mode.pot
done
```

The extractor refuses to run when a file with texts is missing from
`locale/POTFILES.in`, and the package build fails when the template is stale.
To try a translation from the build tree, compile the catalogs and point the
application at them:

```bash
for po in locale/*.po; do
    l=$(basename "$po" .po); mkdir -p /tmp/bgm-locale/$l/LC_MESSAGES
    msgfmt -o /tmp/bgm-locale/$l/LC_MESSAGES/bigame-mode.mo "$po"
done
BIGAME_LOCALEDIR=/tmp/bgm-locale LANGUAGE=pt_BR bigame-engine/target/debug/bigame-ui
```

### 📦 Packaging

`pkgbuild/PKGBUILD` builds `main` from GitHub (or the copy named in
`BIGAME_SOURCE`, see [Install](#-install)) with
`cargo build --release --frozen -p bigame-ui -p bigame-daemon` (LTO), compiles
the catalogs and runs `cargo test --release --frozen --workspace` in
`check()`, which also fails on a stale translation template.

One run checks every pull request and every push (details in
[`docs/CI.md`](docs/CI.md)), with two jobs in
parallel:

- the code (`.github/workflows/backend-tests.yml`): formatting, Clippy with
  warnings as errors, the tests, `cargo doc` with warnings as errors, the
  helper's authorization test as an ordinary user, the translation template
  and catalogs;
- the package (`.github/workflows/build-package.yml`): a `makepkg` build of
  that very commit with `pkgbuild/PKGBUILD`, checked with namcap,
  `desktop-file-validate`, `appstreamcli` and a look at every file it
  installs; the package is kept as an artifact.

Pushes to `main`, `testing-*` and `stable-*` run as *Build Package*; a
successful one is what the BigLinux package builders build. Pull requests run
as *Package check*, which is not handed to them.

## 💜 Credits

### 👤 Author and lead developer

**Rafael Ruscher** · <rruscher@gmail.com>

I have always loved games, and I am a firm believer in gaming on Linux. In
recent years, with Valve's constant work, compatibility has become almost
complete. I play with friends like **Barnabé di Kartola** and follow
**Alessandro** and **Pacheco** of the **System Infotech** channel, who play
every day; seeing BigLinux in action on their channels keeps me going. Big Game
Mode exists so this community gets the most out of its hardware, with the latest
technology for every frame.

### 🚀 2026 improvements

**Rafael Ruscher** · <rruscher@gmail.com>

- 🦀 The application, the root helper and the project's tools, in Rust with GTK 4
  and libadwaita.
- ⚡ Turbo on falcond, with per-game profiles and everything given back at the end.
- 📚 The game library, with Linux ratings, anti-cheat status and players.
- 🧠 AI Graphics, *Measure in this game*, telemetry and the crash watch.
- 🌍 The interface in 29 languages, and the automated tests behind each version.

<div align="center"><img src="docs/screenshots/credits.png" width="860" alt="The Credits page of the About window: lead developer, 2026 improvements and special thanks"></div>

### 🙏 Thanks to

Bruno Gonçalves, Barnabé di Kartola, Alessandro and Pacheco (System Infotech),
Narayan Silva (Nara Linux) and the BigLinux community.

## 🧱 Built on

Big Game Mode builds on third-party projects, each with its own authors and
license:

- **System:** [falcond](https://git.pika-os.com/general-packages/falcond)
  (PikaOS), [sched-ext](https://github.com/sched-ext/scx) and `scx_loader`,
  power-profiles-daemon, systemd, D-Bus and Polkit.
- **Games and graphics:** [OptiScaler](https://github.com/optiscaler/OptiScaler),
  Gamescope and Proton (Valve), DXVK, VKD3D-Proton,
  [lsfg-vk](https://github.com/PancakeTAS/lsfg-vk), MangoHud and vkBasalt. The
  vkBasalt **Nara Linux** look is by Narayan of the
  [Nara Linux](https://www.youtube.com/watch?v=GGBC-qMB_0Y) channel and uses
  shaders from [ReShade](https://github.com/crosire/reshade-shaders) and
  [SweetFX](https://github.com/CeeJayDK/SweetFX), downloaded only when that
  look is chosen, at fixed versions checked by SHA-256. DLSS, XeSS and FSR
  belong to NVIDIA, Intel and AMD under their licenses.
- **Application:** Rust, GTK and libadwaita (GNOME), gtk4-rs, zbus, Tokio,
  Serde, ksni and gettext.

## 📄 License

Distributed under the **GPL-3.0-or-later**. See [LICENSE](LICENSE).

<div align="center">
<sub>Made with 🎮 for the <b>BigLinux</b> community.</sub>
</div>
