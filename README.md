![LiquidBar, a liquid glass taskbar for Windows 11](docs/images/hero.png)

# LiquidBar

![Icons lifting, a live preview, now playing, the glow and Quick Settings](docs/images/liquidbar.gif)

A small liquid-glass taskbar for Windows 11, in Rust. Painted on the CPU, no web view or graphics driver. The glow under a click is a small HDR layer, brighter than white on displays with HDR on.

**Lighter than the Windows taskbar:** about 27 MB of memory, against about 250 MB for the Windows process that runs the taskbar. [See the numbers](#how-light-it-is).

## Download

**[Download LiquidBar.exe](https://github.com/Rkaaayy/LiquidBar/releases/latest/download/LiquidBar.exe)** for Windows 11 (64-bit). It is one file, under 1 MB, with nothing else to install.

1. Move it to a folder you will keep, such as `Documents\LiquidBar`.
2. Double-click it. If Windows shows "Windows protected your PC", choose **More info > Run anyway**. It appears because the app is not signed.
3. To open it every time you sign in, click the gear on the bar and turn on **Start with Windows**.

To go back to the Windows taskbar, click the gear and choose **Quit LiquidBar**. To remove LiquidBar, turn off **Start with Windows**, quit it, then delete its folder and `%APPDATA%\LiquidBar`.

To update later, click the gear and open **LiquidBar settings > Behaviour > Check for updates**. Your settings are kept.
Versions up to 1.0.3 don't have that button: quit LiquidBar and put the new exe in place of the old one.

All versions are on the [releases page](https://github.com/Rkaaayy/LiquidBar/releases).

## Screenshots

| | |
|---|---|
| ![Live previews on hover](docs/images/previews.png) | ![Now playing](docs/images/now-playing.png) |
| ![The glow under a click](docs/images/glow.png) | ![Start](docs/images/start.png) |
| ![Quick Settings](docs/images/quick-settings.png) | ![Notifications and calendar](docs/images/calendar.png) |
| ![Settings](docs/images/settings.png) | ![LiquidBar on a monitor](docs/images/monitor.png) |

<sub>Drawn by LiquidBar itself, with sample apps, music and notifications.</sub>

## What it does

| On the bar | Does |
|---|---|
| Start, or the Windows key | Glass Start panel: type to search, pinned apps, all apps, power. Right-click an app there to pin it |
| Apps | Click opens, switches or minimises; click again cycles windows. Hover for live previews. Middle-click opens another. Drag to reorder |
| Drag a file onto an app | Hold for half a second to bring its window up, or let go on the icon to open the file with that app (not Store apps or File Explorer) |
| Right-click an app | Its recent files and tasks, pin, close |
| Island | Appears while something plays. Apps that don't tell Windows what they play are found by their sound: those show the window title and a mute button only. Hover for progress, previous / play / next; click it to jump to the player |
| Volume | Drag, or scroll anywhere on the bar. Click the speaker to mute or unmute, and to pick the output, microphone and volume per app |
| Privacy alerts | A small glowing icon while an app uses your microphone, camera or location. Hover to see which app, click for Windows' privacy settings |
| Battery | On laptops: the percentage, green while plugged in, yellow with energy saver, red at 20% or less. Hover for the time left, or the time until it is full |
| Network (Win+A) | Quick Settings: Wi-Fi, Bluetooth, dark mode, volume, brightness. **Networks** joins a Wi-Fi network, **Sound** picks the output and microphone |
| Arrow and small icons | System tray. Icons you set to always show in Windows sit on the bar, the rest are behind the arrow. Left and right click work as usual |
| HDR | Turns HDR on or off for the monitor that bar is on. Bright means on. Hidden if the monitor has no HDR |
| Rings | Task Manager. Outer ring is CPU, inner is memory |
| Clipboard | Windows' own clipboard history. Click an entry to paste it, × to remove it |
| Timer | A countdown, shared by all monitors. It rings once; click it to stop |
| Clock (Win+N) | Notifications and calendar |
| Gear | LiquidBar's own menu: settings, **Start with Windows**, **Rest this screen**, quit |
| Thin line, far right | Show desktop |

Click the gear, or right-click an empty part of the bar, for the **Start with Windows** slider, **LiquidBar settings** and **Quit**. With the slider off, Windows starts with its own taskbar. Settings has five pages:

- **Look:** glow on click (0 to 100, 0 is off), size, screen edge (bottom or top), position (left, centre, right, apart), glass, colour, corners, icon lift, auto-hide
- **Apps:** combine windows, names, previews, what a click does, which display lists what, volume by scrolling, attention, End task
- **Buttons:** every button can be hidden, and the island limited to apps that report what they play. Off at first: search, task view, widgets, network speed, keep awake, seconds
- **OLED:** burn-in protection, see below
- **Behaviour:** start with Windows, the Windows key in games, volume by scrolling, replace the taskbar, all displays, reset

Scrolling on an app changes only that app's volume while it plays sound. Quick Settings > Sound lists all of them.
Win+1 to 9 open the apps in the bar's own order.

## How light it is

| | Memory |
|---|---|
| **LiquidBar**: bar, Start, Quick Settings, notifications | **27 MB** |
| Windows Explorer: taskbar, desktop and folder windows | 252 MB |
| Windows Start menu | 326 MB |
| Windows Quick Settings and notifications | 23 MB |

LiquidBar used about 0.05% of the processor over 45 seconds of sitting idle.

Measured on one Windows 11 PC with two monitors and a 16-thread processor, as private working set, soon after LiquidBar
started, once its panels had been opened. It uses more after a day or so. The Windows figures are from an earlier run, and were higher when measured again. Yours will differ. Explorer's figure covers more than the taskbar, and Windows does not report the taskbar on its own.
These Windows processes keep running while LiquidBar is open, so it does not free their memory.

## OLED screens

Off until you choose a display under Settings > OLED. Then the bar drifts a few pixels over several minutes, fades
20 seconds after you leave it, swaps the bright HDR pill for a calmer one, and slides away after 5 minutes without
input. **Rest this screen**, also in the gear menu, turns one display black until you move the mouse there or click it.
This lowers wear from the bar; it cannot undo burn-in, and the monitor's own care functions should stay on.

## Games

The bar hides and stops working while a game or video fills its screen, also when you click another monitor.
The Windows key brings it up over the game; press it again to go back. The keyboard hook has its own thread, so
painting never delays a key. Two cases it cannot help with: a game run as administrator (Windows keeps its keys from
other programs) and true exclusive full screen, where any window on top makes the game minimise.

The keyboard shortcuts are only taken over while LiquidBar replaces the Windows taskbar.

## Run

    LiquidBar.exe                  replaces the Windows taskbar until you quit
    LiquidBar.exe --keep-taskbar   sits above the normal taskbar instead
    LiquidBar.exe --quit           closes a running copy

A second tiny process waits for the bar to exit and restores the Windows taskbar, even after a crash.
Start it from File Explorer. Launched from inside another Store-style app, Windows keeps its registry changes
(start with Windows, dark mode) in a private copy that has no effect.

Every change to your pins and settings is saved at once, in `%APPDATA%\LiquidBar\liquidbar.cfg`, with the version before it beside it as
`liquidbar.bak`. They stay through restarts, updates and moving the exe. To start afresh, quit LiquidBar and delete that folder.

## Updates

**Settings > Behaviour > Check for updates** downloads the newest version, checks it against the checksum GitHub publishes, and restarts into it.
If it can't be verified or won't start, the version you have stays. With **Update automatically** on, LiquidBar does this once a day and restarts
while you're away from the PC. It is off unless you turn it on, and LiquidBar only contacts GitHub when it looks for updates.

## Build

    cd liquidbar
    cargo build --release

If linking fails with error 1104 the folder path is too long; move the project or set `CARGO_TARGET_DIR` to a short path.

## Limits

- The bar refracts the wallpaper, not windows behind it. Panels frost what was behind them when they opened.
- Night light, and Wi-Fi networks that need more than a password, open Windows Settings.
- Tray icons are only shown while LiquidBar replaces the Windows taskbar.
- Choosing a sound device also makes it the default for calls.
- The bar sits at the bottom or top, not at the sides. Unread counts on icons are not available to other programs.
- Auto-hide, and the top edge, switch on Windows' own auto-hide while active, and put your setting back afterwards.
- Start pins begin with the bar's pins; Windows' own Start pins are not imported.
- Notifications can be read, dismissed or used to open their app, but reply buttons are not shown.

## Source

`main.rs` windows and loop, `bar.rs` layout, input and painting, `panel.rs` the pop-up panels, `keys.rs` the Windows key,
`opts.rs` the settings, `jump.rs` recent files and tasks, `tray.rs` tray icons, `wifi.rs` networks, `hdr.rs` HDR, `audio.rs` volume and devices, `work.rs` background jobs and clipboard, `drop.rs` dragged files, `timer.rs` the countdown, `update.rs` new versions, `battery.rs` the battery, `rest.rs` the black screen, `glass.rs` the material, `glow.rs` the light under a press, `canvas.rs` and `text.rs` drawing,
`apps.rs` windows and icons, `shelf.rs` Start icons kept ready, `sensors.rs` microphone, camera and location use, `media.rs` now playing, `sys.rs` taskbar, stats and settings, `wic.rs` images.
