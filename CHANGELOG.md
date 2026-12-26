# Changelog

What changed for the person who plays, newest first. The current version is also
in the [README](README.md#-whats-new-in-313).

## 3.1.3

**A change that fails halfway leaves your settings as they were.**

- **Turbo** switched on while an earlier one is still being cleaned up stays
  whole, and its preset comes back after a restart even when falcond is still
  starting.
- **MangoHud** refused by one launcher is put back as it was in the others.
- **Frame generation:** a profile that was set aside is kept when lsfg-vk's
  file cannot be written, or when the general switch in Tuning is turned during
  a save.
- **FSR 4:** a renamed game whose first save fails still has the upgrade in its
  Steam launch options when you save again.
- **Game information:** a player count Steam refuses is asked for once an hour.
- **Graphics cards:** an AMD card is named by its exact model on every page. A
  Radeon RX 9060 XT was shown as an RX 9050.

## 3.1.2

**Turbo, MangoHud and frame generation keep the values that are yours.**

- **Turbo:** turned off after a restart, it gives back the values your session
  has now, not older ones, and a page left open cannot undo a Turbo just
  switched on.
- **Frame generation (lsfg-vk 2.x):** saving a game keeps the name of your
  profile and the options only lsfg-vk has, and the general switch in Tuning
  puts every profile back as it was.
- **MangoHud**, when you switch it on, goes into every launcher that has the
  game, not only the first, and a choice you made in Lutris yourself stays. AI
  Graphics says what it counts beside generated frames.
- **Heroic:** a frame limit keeps the other DXVK options you set there.
- **Game information:** games a source never answers for no longer keep the
  others waiting.

## 3.1.1

**What is yours stays yours, and the application says what really happened.**

- **Profiles:** a save asks before it replaces another profile, and the editor
  asks about unsaved changes. Renaming or deleting a profile takes its options
  out of Steam and Heroic, and leaves the ones you typed.
- **AI Graphics** asks before it replaces a file a game update or another
  program changed, and keeps a copy. **Repair** puts changed files back, not
  only missing ones. A game with anti-cheat is offered no graphics layer.
- **DNS:** a server you set by hand is kept, and a change that fails is undone
  whole.
- **Damaged settings files** are kept as a copy, and one no longer stops Turbo.
- **Measure in this game** can be stopped at any time.
- **Home** says when Turbo could not be turned off, and **Back to normal**
  copies the settings files before it resets them.
- **The library** works with the keyboard and with a screen reader, and shows
  which game is running. Names with `&` or `<` are shown whole.
- **Less memory:** AI Graphics, the profile editor and the wizard give theirs
  back when closed.
- **Chinese** is now two translations, simplified and traditional.

## 3.1.0

**Your game profiles reach the game, and Turbo gives back what it found.**

- **Profiles are saved where falcond reads them.** BigLinux's falcond reads
  `/etc/falcond/profiles/user`; profiles were saved in the other directory it
  can be built with, so a saved profile was never applied. The directory now
  comes from the installed falcond, and profiles left in the other one are
  moved the next time the helper starts.
- **Turning Turbo off restores the power profile and the CPU scheduler you
  had,** also after falcond crashed or the computer lost power in the middle
  of a game. When what was there before cannot be recorded, Turbo does not
  start and says why.
- **One state everywhere.** Home, the tray, Optimization and Details read the
  same state, and a profile is *applied* only when the falcond running now
  confirms it for this game.
- **One action for each state** on Home: open the library, see what is active,
  see the diagnosis, how to solve it, or try the restoration again.
- **Measure in this game** (formerly Measure the difference) answers in one
  sentence whether Turbo is worth keeping on for that game.
- **Installing falcond:** the command shown fits the system, and the games
  that call Feral GameMode are named before it is removed.
- **Window Maker and wlmaker** are the desktop: Network and apps never offers
  to pause or close them.
- The presets are called **Performance**, **Quiet** and **Visual quality**.

## 3.0.0

**A new layout, one purpose per page.** Seven pages became six, in the order
a person uses them:

| Page | What it holds |
|---|---|
| **Home** | One **Turbo** card (the switch, the three presets under it with what the chosen one does, and Back to normal) and a **Now** card with the game being played. |
| **Games** | The library (formerly Profiles): every installed game, its profile, its compatibility, anti-cheat and players. |
| **Optimization** | Tabs: **Overview**, **Tuning**, **Details**, **Network and apps**. |
| **Telemetry** | The live charts, second by second. |
| **Records** | Tabs: **Reports**, **Games that crashed**, **Logs**. |
| **Settings** | Appearance, background start, notifications, game information, advanced options. |

- **Recommendations instead of Problems:** each says whether it is
  *Recommended*, needs your *Attention*, is *Not supported* on this hardware,
  is *Informative*, *Already adequate*, or *Needs measurement*, and leads to the
  page that changes it.
- **Every game's Linux compatibility, anti-cheat and players:** Steam's
  games and, from 3.0.0, those of Heroic, Lutris and Faugus too: a Linux build
  says **Native**, a Windows one is matched to its Steam version by its exact
  title. See [Game information](README.md#-game-information).
- **The Now card** on Home: the game's cover, launcher, how long it has run,
  its ProtonDB and anti-cheat tags, and one coloured flag per feature it
  really got (active, configured but not seen, off, unavailable).
- **Simple and advanced share everything:** simple mode hides the Tuning,
  Details and Logs tabs instead of whole pages, and a page saved by an older
  version opens where its content went.
- **Icons that are not in every theme** ship with the application, so no
  page shows a missing image outside BigLinux's icon theme.
- A game whose anti-cheat refuses Linux is said before **Play**, and the
  window never leaves the focus on a notice's button (keys meant for a game
  could press it).

## 2.4.1

**A game that crashes is said, with what was in it.** Cyberpunk 2077 closed
after 25 minutes on an access violation in its own scripts, and Big Game
Mode only said "Cyberpunk 2077 closed", as for a game quit from its menu.

- **A crash is told from a quit,** from what it leaves and only what was
  left while the game ran: the game's own crash report (REDengine, Unreal
  Engine, Unity), a crash reporter still open, how the kernel says the
  process ended (a crash signal, or the code Wine ends a Windows game with
  when an exception stops it), the kernel's out-of-memory killer, and
  systemd-coredump's record.
- **The notice says what was in the game** besides the game itself (vkBasalt,
  FSR 4, Wine FSR, MangoHud, lsfg-vk, OptiScaler, Gamescope), read from the
  game while it ran, never from settings, with the game's reason and how
  many times it crashed this week.
- **Leave them out of this game:** one button keeps vkBasalt, FSR 4 and
  Wine FSR out of that game alone from its next start, written where its
  launcher reads it (an open Steam is closed and opened again around the
  write, never while it runs a game). Nothing changes until it is chosen;
  Games puts them back.
- **FSR 4 can be switched off for one game**, whatever the Visual quality preset
  asks for the others.
- Details lists the last crashes, the support report carries them, and
  falcond's VRAM protection error is said in your language.

## 2.4.0

**First, do no harm.** A full review asked one question of every feature:
can it make a game slower without saying so? Where it could, it no longer
does.

- **Three presets, honest names.** **Performance** adds nothing, **Quiet** caps
  the frame rate at a rate that fits the screen (the refresh rate up to
  75 Hz, half of it above: 80 on a 160 Hz screen, so every frame stays up
  for exactly two refreshes), and **Visual quality** sharpens with no cap. Before,
  *Locked 60 FPS* and *Enhanced graphics* capped every game at 60, which on
  a 144–165 Hz screen without adaptive sync judders. A game that generates
  frames is never capped (under 60 it rendered 30). Saved presets load as
  the one that took their place.
- **A game's frame limit without Gamescope.** It used to start nested
  Gamescope for `-r`, which did not limit and made frame pacing worse; now
  DXVK and VKD3D-Proton hold it (MangoHud in native games).
- **Profiles keep falcond's protections:** a game's own profile no longer
  drops the VRAM protection and split-lock setting falcond's Proton profile
  gives every Proton game. No CPU scheduler is pressed on anyone: none was
  measured faster, and one set for the whole desktop is pointed out.
- **Out of the way while you play.** Nothing is read behind a game (a
  Details page left open used to read the game's memory map and the GPU's
  sensors every few seconds), the game's exit is an event instead of a
  process scan, the library is not rescanned during the game, in-game
  notifications wait in the notification list, and Big Game Mode's disk
  reads yield to the game's.
- **AI Graphics' Recommended installs only what was verified;** a game
  that ships AMD's FidelityFX API keeps its own FSR (FSR 4 through Proton)
  on RDNA 4, and OptiScaler's frame generation is an experimental choice,
  never planned on a GeForce GTX.
- **Simple mode, the default:** Turbo says ON or OFF in words, three
  choices, **Play** on every game and **Back to normal** to undo it all.
  Settings → Advanced brings Tuning, Details and Logs back.
- **Telemetry has its own page**, in the sidebar in simple mode too: the
  processor, memory, disk, network and one card per GPU, each with a chart
  of the last minute. The cards keep their size and place whatever the
  readings say, and the whole page fits the window.
- **One look on every page:** Home, Profiles, Tuning, Details, Logs and
  Settings use Telemetry's cards, with an icon and a title in each card's
  header, laid out in columns on a wide window and one under the other on a
  narrow one. Turbo's button is as it was.
- **What no setting fixes, said plainly:** a game library on a hard disk,
  adaptive sync switched off, and Steam launch options with a wrapper but no
  `%command%` (with a one-click fix).
- **No scheduler left behind:** a sched-ext scheduler nobody asks for (left
  by falcond, which put it back after every game) is unloaded as Turbo
  switches, and saving Tuning no longer restarts falcond under a running
  game.
- **AI Graphics, safer to leave:** every game's graphics restored in one go
  (Settings → Advanced, or `bigame-ui --restore-all-graphics` before removing
  the package), and a game that got anti-cheat in an update while OptiScaler
  is in it is named.
- **Lighter in the tray:** about 117 MiB after the window closes, from about
  480 MiB.

## 2.3.2

A stability release, from a full review of the code, the helper and the
package.

- **Turbo on processors falcond cannot run on** (Sandy Bridge, Ivy Bridge and
  older with a falcond built for x86-64-v3) no longer switches itself off a
  few seconds after it starts, while the power profile stayed at performance.
  See [CPU compatibility](docs/CPU-COMPATIBILITY.md).
- **Nothing left behind:** turning Turbo off or changing the preset reaches
  Steam and Heroic once they are closed, and deleting a profile takes its
  launch options out of Steam, Heroic and Lutris. Profiles says which launcher
  to close when one was open.
- **Your settings stay yours:** only what Big Game Mode added is removed,
  account by account (a native and a Flatpak Steam are two installs); your
  own launch options, Lutris' MangoHud line, and MangoHud and vkBasalt files
  (also ones that are not UTF-8, and dotfile-manager symlinks) are kept.
- **AI Graphics** makes one change at a time to a game, so a double click can
  no longer mix two installs' backups; Restore from Profiles works as on the
  AI Graphics page.
- **Idle cost:** one systemd reading for the tray and Home, no property cache
  traffic, slower polling while a game runs, and nothing woken while the
  window is hidden.
- **Game detection:** Electron/Chromium helpers, the Steam runtime's locale
  tools, Windows installers (`msiexec`, .NET) and crash reporters are not
  taken for the game.
- **A stricter helper:** `/run` and the machine-wide `/sys` trees read-only,
  memory and task limits, no systemd reload when nothing changes, profiles
  named after system processes refused. Its Polkit messages are now
  translated with the rest of the application.
- **Quality:** Rust 1.88 declared (the real minimum), French, Chinese and
  other languages get their own "label: value" punctuation, and the About
  dialog names the developer.

## 2.3.1

- Processors without AVX2/BMI2: a falcond built for x86-64-v3 is named as
  the cause instead of a retry being suggested, and Turbo comes on with the
  general settings
  ([#4](https://github.com/biglinux/bigamemode/issues/4)).
- A falcond that crashes at start no longer stays enabled; the Steam
  runtime's `ldconfig` is not taken for the game.

## 2.3.0

- **Big Game Mode** is the name you see everywhere; package names, the
  application id and file locations are unchanged.
- **The tray is a quick control:** Turbo on or off, the four presets, and its
  own symbolic icon drawn in the panel's colours.
- **Launchers opened before a preset** (Steam, Heroic, Lutris) are offered a
  reopen from a notice at the top of any page, never while one of their games
  runs.
- **Profiles:** the wizard is the main way to create one, and a profile can be
  started from its editor with **Launch (Turbo)**. Home names the CPU and every
  GPU, the gaming one first on hybrid laptops.
- **lsfg-vk 2.x:** its configuration format is read from the installed
  library and written in that format; a `Lossless.dll` lsfg-vk cannot use is
  reported instead of letting the game fail.
- **Hybrid NVIDIA laptops:** Gamescope no longer crashes (the render-offload
  variables reach only the game), and nested Gamescope shows the game the
  screen's size instead of 1280×720.
- **Turbo** rolls back cleanly when falcond fails to start, and a preset leaves
  nothing behind once Turbo is off. Restore Defaults now resets everything
  Tuning shows.
- **Game detection** reads Steam, Heroic and Lutris libraries directly and no
  longer takes launchers, trials, bootstrappers or scripts for the game.
- **AI Graphics:** frame generation is shown active only when OptiScaler's log
  proves it; Restore and Repair are safer; the download cache keeps only the
  releases games use; a game's built-in FSR under VKD3D-Proton stays its own.
- **A stricter privileged helper**, and about 0.15 % of one CPU core while idle
  in the tray (2 % before).
- **No extra repository needed:** falcond, lsfg-vk, sched-ext, Gamescope,
  MangoHud and vkBasalt are optional. What needs one says so and how to
  install it.

## 2.2.0 and 2.1.0

- **2.2.0:** a welcome screen, a rewritten About and Help; Tuning with
  Gamescope always in view and vkBasalt looks (CAS or the Nara Linux style);
  game profiles with the same rows as Tuning, reaching Steam and Heroic games;
  Launch (Turbo) through every launcher; a redesigned AI Graphics window;
  background programs can be closed or paused, a measured DNS applied with a
  backup, and falcond handed back and taken again.
- **2.1.0:** Turbo presets chosen before switching it on; a redrawn Home;
  Tuning, game profiles and the profile wizard on one model with every
  conflict asked; Gamescope and Wine FSR reach Steam games through their launch
  options; Details tells when falcond does not apply a game's profile, and why.
