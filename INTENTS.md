# Intents

The user's decisions and stated wants for this project, plus a log of how they change.
Everything here comes from the user. Agent-made decisions do not belong in this file.

## Current intents

### Project

- Build a custom Wayland compositor/shell, written in Rust with Smithay.
- Prepare custco for a public repository with an MIT license and a public-facing README.
- Build custco as a personal experiment in having AI write the entire desktop without hand-written code. Keep the code small and easy to modify, with minimal configuration for things like per-window tweaks that should not require a restart. Encourage forks for different design directions and welcome patches aligned with custco.
- Keep a familiar desktop for conventional apps and use managed layouts to experiment with agent-oriented workflows. Keep the taskbar and switchers native for speed and synchronization.
- The repo is `puntium/custco`, and the git author email is `self@puntium.me`.
- custco can be the root compositor in a Wayland session. The user wants to use it that way on their own account (`viber`), choosing it as a session in GDM.

### Development

- Use Nix facilities for dev dependencies and the toolchain.
- Agents and the user test within a nested Wayland session, because the compositor will need restarting a lot in the early days.
- There is a QEMU-based test VM the user can play with, for trying custco as the root compositor. It runs Quickshell with a sample configuration on startup, and resizing its window resizes custco's screen to match.
- In a maintainability pass, dead code goes, and a repeated pattern gets an abstraction pulled out of it when there are 3 or more instances of it.
- The user wants to be able to iterate on custco without restarting a running session all the time, without sacrificing performance. The point is to run with tweakable behaviour on their main desktop, so whatever makes behaviour swappable has to work in the real daily session, not only nested or in the VM. They've asked for architectural options for this, and haven't picked one.

### Rendering

- Use the GLES renderer for now.
- custco requests real-time scheduling directly from the kernel when supported, with special privileges for custco itself.
- custco supports variable refresh rate (VRR / Adaptive-Sync) on DRM outputs. The primary test hardware is the Intel Panther Lake laptop (`xe` driver), whose `eDP-1` panel (`NE135A1M-NY1`) supports VRR at 30–120 Hz and PSR2, with no Panel Replay.
- VRR is set with a `vrr` setting in the config file, with three modes: `off`, which is the default, `on`, which enables VRR on every VRR-capable output, and `on-demand`, which enables it on an output only while a fullscreen or `full-screen-view` window occupies it and falls back to fixed refresh on the normal desktop, so PSR2 stays active at static idle.
- VRR is configurable, off by default and hot-reloadable because enabling it on Intel eDP without Panel Replay can disable PSR2 and regress static idle power, and the user wants to A/B test power and smoothness live. Toggling `vrr` in the config file applies immediately to running DRM outputs without restarting custco, and is a clean no-op nested.
- Per-output `vrr` overrides are wanted if they fit cleanly with custco's KDL conventions. Starting with a top-level `vrr` option is fine while there's no outputs block.
- VRR is only enabled on an output that actually reports VRR support. The log says clearly when VRR is enabled, disabled, or rejected by the kernel or driver, and a failure doesn't take the output down. A connector's VRR capability is logged alongside its monitor and mode info.
- With VRR on, a frame with no damage queues no page flip, so the display drops to its VRR floor when idle, and clients get a variable refresh in `wp_presentation` feedback instead of a fixed refresh period.
- With VRR on, the frame pacer draws and presents a new frame immediately after an idle stretch rather than waiting for a projected fixed-grid vblank, keeps pacing back-to-back frames at max refresh with its learned budget, and doesn't count VRR-stretched intervals as late misses or let them bloat the time it sets aside.

### Config file

- custco has a config file, in KDL, similar to niri's.
- What the config file controls is kept relatively small, and everything it controls can be changed on the fly by a reload.
- custco notices when the config file changes and reloads it while running. A changed file is parsed and validated first, and is applied only if parsing and validation both succeed fully. Problems are reported through an appropriate error channel.
- When a reload succeeds and custco is the root compositor, custco pops up a notification saying so. Nested, it doesn't.
- There is a system fallback config file, in a standard location under `/etc`. custco looks for it there, and prefers a config file found in the user's directory.
- The config file can list programs to start when custco starts, with niri's `spawn-at-startup` key.
- The other things it sets are listed with the features they belong to below.

### Keys and shortcuts

- Win+Enter opens a new terminal window. The terminal command is set with a `terminal` option, and defaults to Ghostty.
- Win+Space opens the system launcher. The launcher command is set with a `launcher` option, and defaults to fuzzel.
- The volume keys and screen brightness keys work (see Brightness).
- The config file can set a single `volume-command` for the volume keys, like `brightness-command` for the brightness keys.
- The power key does nothing in a custco session, rather than shutting the machine down. Fn+Escape on the user's HHKB sends it.
- Quitting custco with Ctrl+Alt+Backspace asks for confirmation when custco is the root compositor.
- When custco runs nested inside another compositor, it asks the outer compositor to inhibit its keyboard shortcuts, so they go to custco instead.
- Shortcuts aren't special-cased for nested mode. They're the same nested as in a session.
- custco honours keyboard shortcut inhibition from its own clients, so a custco nested inside custco gets its shortcuts too. Win+Escape is the escape switch from a client that's inhibiting custco's shortcuts.
- Super+number is handled by custco even while a client is inhibiting its shortcuts, as kagami does in grab mode, so there's a way back out of a full screen view. When there's nothing for the number to switch to, the key goes to the app.
- Window rules can tag windows with a group and a separate setting maps letters to groups. Super+letter focuses a window in that group. With one of those windows already up, the same shortcut brings up an Alt+Tab switcher limited to that group. These shortcuts respect keyboard shortcut inhibition. In the user's current profile, Super+K is for kagami and Super+C is for the work (default) Chrome windows.
- The keyboard's xkb settings come from systemd-localed, the ones `localectl set-x11-keymap` sets, the way niri does it, so the user's Caps Lock to Ctrl remap works with custco as the root compositor.

### Title bars

- Windows are floating and have title bars. Windows that draw their own title bar, like Chrome, don't get custco's.
- Title bars follow the "Swatch" variant of the neo-brutalist "Slab" mockups: a black outline, a pastel bar colour per app that washes out when unfocused, an uppercase monospace title, and diagonal hatching. No hard offset shadow under windows.
- The process name shows in the title bar, the way the "Label" mockup has it. It's the basename of the first part of the command, not the whole command line.
- The hatching only ever draws whole slashes, never partial ones cut off at either end.
- The slashes have a slight 3D look, as if each one is cut into the material. Their shadows and highlights take their colour from the bar's colour, rather than being neutral grey.
- Title bars have an X button in the corner that closes the window. Its X has the same engraved look as the slashes, with thinner strokes than the first mockup.
- Title bars have a minimize button next to the X button. On the desktop workspace it's a normal minimize. In a layout it removes the window from the current layout.
- Windows that draw their own title bar are told, through the protocol for it, to offer a minimize button.

### Moving windows

- Windows can be dragged around. Holding Super while click-dragging moves the window under the mouse from anywhere on it.
- Two-finger scrolling that starts with the mouse over a window's title bar moves the window around the screen. Holding Super while two-finger scrolling moves the window under the mouse from anywhere on it.
- Two-finger dragging always moves the window along with the fingers, whether or not the user has natural scrolling on. There is no case where it moves the opposite way.
- A window's title bar is orange while a two-finger scroll would move it, so it's clear whether scrolling again moves the same window.
- Hovering over a window while holding Super also shows a button in the middle of the window that toggles whether the window is always on top (see Always on top and window rules), and a "Remove" button next to it that takes the window out of the current layout.
- Windows can be moved around with the keyboard (see Snapping and maximizing).
- Moving a window keeps the same margin as snapping and maximizing: a window squeezes against the side margins rather than the screen edges, can't go below the margin above the bottom of the screen, and stops at the margin below the top of the screen or the panels there, growth from a squeeze included.
- Experiment: a window moved against the left or right side squeezes up against it, and no part of it goes past that side. The further it's pushed, the narrower it gets, and it grows taller to keep its overall pixel area. The top and bottom of the screen don't squeeze windows.
- A window growing taller from a squeeze doesn't grow off the top or bottom of the screen. A window squeezed against a side near the bottom grows upwards.

### Where new windows open

- A window that names another window as its parent, as a dialog does, opens centred over that parent.
- Windows that can't be resized aren't special-cased for now. That's too coarse a signal to place windows by.
- A window that says it's modal and names no parent, as the `browser-picker` window does, opens centred on the current screen, as it does on other desktops.

### Fitting windows on the screen

- A window that's too wide for the screen, too tall for it, or both is automatically downsized to fit within the available space.
- New windows aren't placed with their bottoms off the bottom of the screen.
- Windows should have some memory of their size on each monitor. For example, a window taken from one monitor to a bigger one and made bigger there goes back to the size it had on the original monitor when it's dragged back to it, while it's still being dragged. Wanted later. It's written up in `follow-ups/`.

### Snapping and maximizing

- Win+Left snaps a window to the left half of the screen and Win+Right snaps it to the right half.
- Snapped windows keep a margin from the screen edges, 10px to start with, set in the config file. Maximized windows keep that margin on large displays (4K/5K/6K external monitors), but on the desktop workspace on smaller, laptop-sized screens, maximized windows have no margin.
- Snapping is stateful. From the left half, Win+Up snaps to the upper left quarter. Win+Down from there returns to the whole left half, and Win+Down again snaps to the bottom left.
- A window snapped to the left half goes back to its unsnapped position on Win+Right. Another Win+Right snaps it to the right half.
- Double-clicking a window's title bar maximizes it, with a transition animation. Win+Up maximizes an unsnapped window. Every move with Win+arrows glides the same way: snapping to halves and quarters, unsnapping, maximizing and unmaximizing.
- While a window glides, its old contents crossfade to its new contents rather than switching in one frame. The fade starts once the app has drawn at the new size.
- Fullscreen is only ever app-driven, with no custco shortcut for it.
- An app asking to minimize itself behaves like custco's own minimize: the window is removed from the current layout only.

### Resizing

- Windows can be resized by dragging their corners and edges.
- Unlike other shells, resize grab targets appear and fade in as the mouse gets close to them, so it is super clear what the user is aiming for. As the mouse approaches they also grow in thickness, outwards away from the window's center.
- Resize grab targets are about 20% thicker than the original ones.
- Moving along a side bar towards a corner brings the corner target in gradually, so it has already appeared by the time the pointer reaches the end of the side bar, rather than one target abruptly swapping for the other.
- The mouse cursor changes to show when the mouse is in the zone where a resize would start.
- A drag started from anywhere on a corner's grab target resizes from that corner, not just from the very corner.
- Hovering over a window while holding Super also shows the window's current size.
- Holding Super over a window doesn't show resize zones along its edges. They were removed, because the layout mechanism needs much less manual sizing.

### How windows appear

- A window that's raised appears with an animation: as it fades in it also zooms into place, starting a little smaller and above its actual position. Newly opened windows appear the same way.

### Alt+Tab

- Alt+Tab switches between windows, not between apps the way macOS does.
- Alt+Tab goes through the windows in pure most-recently-used order, whichever layout each one is in. Switching back and forth between two windows from different layouts is the most common case, and it has to work.
- The switcher's popover is a horizontal list of the windows' icons.
- When there are many icons to show, the popover takes up to 80% of the width of the screen and wraps the icons into a second and a third row, so the selection is always visible rather than overflowing.
- The popover has a minimum width, so the window title isn't cut off when there are only a few icons.
- While the switcher is up, the chosen window looks normal and is drawn on top of all the others. Every other window is faded, desaturated and transparent, so the selection pops.
- The switcher shows the window of the currently selected icon. If that window is in a different layout, it previews the switch to that layout, with the selected window shown normally and all the other windows recessed.
- Windows transition between the two looks as the user tabs from one to the next, rather than snapping.
- Clicking an icon in the switcher's popover raises that window.
- Moving the mouse over an icon selects that window and temporarily raises it, but only if the mouse moves. A mouse that happens to be right over the popover doesn't select an entry when the user didn't intentionally move it there.

### Kinds of workspace

- custco is to become a hybrid. Some apps just expect standard desktop behaviour from the environment, such as dialogs that pop up on the same screen, and Wayland's protocols don't capture those expectations explicitly. The direction below isn't fully defined yet.
- One special workspace works pretty much like a normal desktop: a task bar at the bottom, freely positioned floating windows, window shortcuts to size things, and new windows just appearing on the same screen, with no custco-style layouts. It's the backwards-compatible home for basic normal desktop apps for now. There is a single desktop workspace.
- Windows on the desktop workspace have drop shadows, with a more pronounced shadow on the foreground window.
- Any new window that isn't explicitly a managed one goes to the desktop workspace. Chrome, Slack, Signal and the like all end up there, rather than in layouts of their own.
- The desktop's task bar is built into custco, for performance, integration and simplicity. It has the same styling as the layout bar had.
- Minimize on the desktop workspace is a normal minimize.
- Terminals can live on the desktop workspace too, Ghostty included: the same terminal program can be used on the desktop and in managed layouts.
- Which windows are managed is determined by the config file rather than by matching a process name: every window is a desktop one unless a window rule specifies it as managed. The default `terminal` passes a class that marks its windows, and a built-in rule makes windows with that class managed.
- A second kind of layout houses a full screen view into another system, like kagami into a remote Mac, or maybe a full screen VM. There can be many of these. A view covers basically everything, with no task bar and no title bar on its window, but the Quickshell bar stays showing.
- kagami's windows are full screen views, through a window rule in the config file.
- A third kind is a more automatically managed system, like what layouts are today. Apps are only admitted to it explicitly, starting with just terminals, and eventually weblet. Each window in it is a single type of thing, with no internal sub-navigation like tabs or list/detail views. custco and its configuration are responsible for managing all these individual objects in the workspace.
- Managed apps have to declare themselves, using some protocol. Terminals are the exception to start with. Eventually the user will wrap or modify terminal apps to give that signal directly.
- Undecided: how the managed kind is divided up and navigated. The user suspects each layout within it will map to a sort of task or workstream. With several workstreams, it could be one flat Super+Tab list, or going to the managed view and then sub-navigating within it.
- The third kind gets built up slowly, while the desktop workspace keeps basic normal desktop apps working.

### Layouts

- A workspace system that has 'layouts' in place of traditional workspaces. The first prototype's model, with a task bar listing every window, was lived with for a day and doesn't work. The model below replaces it, and moves towards more automated window layout.
- The intents below describe layouts as they were before the three kinds of workspace (see Kinds of workspace), which the managed kind is to be like. Which of them carry over to it hasn't been settled.
- Apps that aren't managed no longer get a layout of their own when they're launched: their windows go to the desktop workspace. Before, each app except for terminals got its own layout, which was the window's primary layout.
- In its layout the window is sized automatically, from a preferred size setting for that window in the config file. If the preferred size fits the screen in only one dimension, the window uses that size for that dimension and is maximized in the other. If it fits in neither, the window is maximized. Otherwise it's placed in the centre of the screen, as close as possible to its target setting.
- webmux's window has a preferred size of basically the whole free area of the screen.
- kagami's window has a preferred size that makes it exactly 4K at 2x scaling.
- The Claude Chrome app's window has a preferred size of 1400x1400.
- A window rule can give a window a minimum size hint, with `minimum-width` and `minimum-height` attributes, for windows like a terminal, where fewer than 80 characters across is really painful. The layout algorithm tries to account for these.
- Layouts are per window, not per app: a top-level window gets its own layout, except in the cases below where it joins the layout it came from.
- custco doesn't always have to create a new layout when a new window appears. Tearing a tab off a Chrome window is one of those cases: the new window appears in the same layout and doesn't get a layout of its own, the same as Super+Enter opening a Ghostty in the current layout.
- Each layout tracks which of its windows is the "main" window and which are secondary windows.
- An app written for custco can say, through a protocol of custco's own, that a window it's about to open should be a sub window of an existing layout rather than get one of its own. weblet does this. The app can name another of its windows, and the new one joins that window's layout. With none named, it joins the layout that was up when its command was started. It's a one-way hint, sent before the window first appears.
- Naming a window that belongs to another program, by a ticket that program passes along, is left for later.
- While a tab is being dragged outside Chrome's tab bar, the image Chrome provides for the drag is drawn with the cursor.
- For now, layout is strictly automatic, as something to try: the arrangement of a layout's windows isn't a starting point that manual moves then override.
- A window the user has resized stays that way while nothing is switched. It doesn't snap back to the automatic arrangement because of something unrelated, like pressing Enter in a terminal.
- While a window is being resized, its size is displayed, so the user can read off sizes to give as preferred sizes.
- When a layout's primary window closes while other windows remain in it, one of them is promoted to primary. Fine for now.
- Super+1 to 9 call up the first nine layouts, and Super+0 is one more slot after them. The rest are reached by click and Super+Tab, and reordering decides which ones have numbers.
- Retire the Super+S summon picker from the earlier layout design.
- Super+/ brings up custco's own window finder with a grid of thumbnails of the windows, most recently used first. Typing hides the windows that don't match, and the grid collapses around the ones that do.
- Terminals are a special case, optimized around Ghostty for now. Starting a terminal with Super+Enter in a non-terminal app's layout doesn't create a new layout for it, for now: the terminal's window is added to the current layout, and the windows are rearranged automatically. Terminals are treated as "sub" windows, which tend to get a smaller allocated size and placement.
- On a large, wide screen with room for a layout's terminals side by side at their preferred sizes, they go side by side, rather than being stacked in one column and squashed.
- Super+Shift+Enter creates a new layout where a terminal can be the primary app.
- Switching layouts makes the windows that aren't in the target layout disappear and the windows that are in it appear, and windows that were already visible move to their place in the target layout, animated.
- Super+1, 2, 3 and so on switch layouts. Super+Tab switches layouts in most-recently-used order.
- Super+Tab has a layout switcher UI, like Alt+Tab's. It shows each layout's icon and title, with a zoomed-out preview of its windows, in most-recently-used order. As Tab is pressed again and again, the strip slides leftwards under the current selection to show the new layout being selected.
- A window opens in the layout that was up when its command was started, not the one that's up by the time the window appears. This is for commands run from a terminal that take a while to show a window, after the user has switched to another layout. (Asked for under the first prototype's model.)

### Layout list

- The layout list goes. The desktop workspace's built-in task bar takes its place there, and keeps its styling (see Kinds of workspace). The intents below were written for the layout list.
- In place of the first prototype's task bar at the bottom, there was a list of layouts. Each entry shows the layout's number and its primary app. It no longer shows something like a "(+1)" when other windows have been summoned into that app's layout.
- The list adapts to screen real estate. On a large 5K or 6K display, where the main windows likely won't fill the screen, it can be double height with large icons. On a 13 inch laptop screen it needs to be smaller.
- From the list the user can click to the right app, and can easily see which Super+number combo calls that app up.
- The list keeps showing the text labels for as long as it can as the entries narrow, rather than giving up on the titles early. To that end the space between entries is small, the icons are a little smaller than they first were, and the text is in a taller, narrower font, like the Iosevka the user's Quickshell bar uses.
- A numbered layout's number is a large digit in a lighter colour that sits behind the entry's title, on the right, the way a video game might present it, so that it's almost part of the button's background. The digit fits entirely within the button. This came after a little tag in the top-left corner cut into the icon, and one in the top-right corner fixed that but wasn't liked either.
- Entries don't have per-app swatch colours. All the inactive layouts' buttons share one background colour and look the same, and the active layout's button has another. The active one has no thick bottom edge, since its colour makes it obvious.
- The default background colour of a layout button, the bar's background colour, and the active button's background colour are configurable in the config file.
- The colour behind the numbers is subdued. A layout's number is highlighted only when a window from that layout is asking for attention.
- The entries can be reordered by dragging them, which changes their number assignments.
- App icons that only come as an SVG are shown, like Slack's.
- An app's icon is found through a desktop file's `StartupWMClass` when no desktop file is named after the window's app ID, like Spotify's Flatpak.
- For Chrome windows, the titles in the layout list include the name of the Chrome profile the window belongs to, if that's possible.
- A window rule can say what a window's title in the layout list should be (see Always on top and window rules).
- A window rule can also say what replaces the app name part of a layout list entry, the part that reads "ELECTRON" for Signal. Signal's should read "SIGNAL (WORK)".

### Dialogs and their parents

- A window with a parent stays stacked above that parent.
- Clicking or switching to a window that has a modal dialog raises and focuses the dialog.
- This follows how mutter handles it, which was checked in mutter's source first.

### Always on top and window rules

- Chrome's picture-in-picture window should stay on top of other windows, the way it does on other platforms.
- There's an always-on-top tier of windows, which stays above all the others.
- Being always on top is a dynamic property of a window.
- The config file has a section holding a list of window-matching patterns. A pattern is based on the window's title, optionally its app ID, and optionally a regex matched against its command. A window that matches gets the rule's properties applied automatically when it appears, and always on top is one of those properties.
- A window rule can match on a window's class and specify what its title in the layout list should be.
- A window rule can specify a window's icon directly. It's for telling apart windows whose app gives them all the same icon, like a personal Chrome run from its own user data dir beside the work one.
- While Super is held over a window, a button appears in the middle of the window that toggles whether it's always on top.
- Whether a window is always on top is a per-layout state.

### Touchpad and input devices

- Every touchpad uses libinput's clickfinger click method, hardcoded rather than configured.
- Tap to click is off by default on touchpads, every kind of it: one-finger and multi-finger taps, and tap-and-drag. The config file has an option to turn it on.
- The config file can set a custom touchpad scroll factor per app, because apps use different scroll multipliers and that makes scrolling feel inconsistent from one app to the next.
- The config file can set a scroll factor and a custom pointer acceleration curve per input device. A device block picks the device out by name, and can give its vendor:product ID with `id=` alongside the name to pick it out more precisely.
- There's a way to list the device names custco can match against, and the names stay the same across restarts.
- Natural scrolling for the mouse is a config option, and it's on by default.
- On the user's own laptop touchpad, the start of a movement moves the pointer less than libinput's default, so small precise movements are easier, more like macOS.
- On the user's own external mouse at the dock (a Razer Orochi V2), the pointer is less sensitive than libinput's default, which they found far too sensitive, and small movements especially so.
- Putting two fingers back down on the touchpad stops an app's kinetic scrolling, such as Chrome's, the way it does in GNOME and niri.
- A nested custco learns which way the host's scrolling goes from the host itself, through the standard `wl_pointer.axis_relative_direction` event, rather than a custom protocol. Root custco sends that event to its clients.

### Brightness

- The brightness keys change the brightness of the screen the mouse is on.
- custco catches the brightness keys, and the config file can give a single command that carries out the change, with placeholders for the monitor's identifier and the change asked for, rather than a target level. That command works out how to change the brightness for those parameters.
- Without a brightness command in the config file, custco changes the brightness itself through logind.
- Eventually, custco should have built-in logic for controlling the brightness of external monitors of different types. For now, basic control is enough. The first external monitor that matters is the Apple Pro Display XDR, whose brightness already works in the user's other accounts through special utilities, and custco needs to replicate some of what they do. This is written up in `follow-ups/`.

### Cursor

- The cursor looks the same and is the same size whatever it's over: no bigger over Ghostty than elsewhere, and Quickshell's elements show the cursor theme's cursors, not old-school X11 ones like the pointing finger.
- On the user's 2x screens the cursor is 36 rather than the usual 24, which was too small.

### Screens and the lid

- Clamshell mode: with an external screen plugged in and the laptop's lid closed, only the external screen is on. Opening the lid turns the built-in panel on as well. Unplugging the external screen with the lid closed puts the laptop to sleep. custco does whatever compositors usually do for this.
- At startup, custco logs logind's lid settings when they'd stop clamshell mode working as expected, so a future agent can work out why it isn't.
- custco is robust to a quickly changing screen topology, such as while docking to the XDR, where a screen can appear and then be removed or modified a moment later. Screens coming and going quickly doesn't take down the apps that are running.
- The log shows what custco sees of monitor changes, not only what it does about them: a line whenever a connector's state changes, with the connector's name and whether it's connected, the monitor's make, model and serial from its EDID, the modes on offer and which is preferred, and its tile group and position if it has one. Every line for a screen turning off gives the reason.
- A newly plugged-in screen isn't announced to apps until it has stayed connected for a short settle time, so a screen that appears and is gone again a moment later is never seen by any app.
- On the desktop workspace, custco remembers how windows were positioned on each monitor, so that when monitors are plugged and unplugged, windows go back to their remembered positions and sizes. For each screen it remembers the last size and position each window had on that screen, assuming screens can be identified in a stable manner. The main use case is plugging the laptop, in clamshell mode, into the XDR at home and an Apple Studio Display in the office.
- When sizing an existing window on a screen that hasn't been seen before in the current session (such as plugging an external Pro Display XDR into a fresh laptop session), custco doesn't blow it up huge: it uses the window's configured preferred size, and never resizes the window to exceed the size ratio between the new screen and the previous one (for example, plugging in a screen twice the size never more than doubles an existing window).

### Clients and protocols

- Quickshell is supported in custco.
- custco supports the wp_viewporter protocol, so video players like mpv, which need it, can open a window.
- custco supports the fractional-scale protocol (`wp_fractional_scale_v1`), so apps like Chrome take each window's scale from custco rather than working it out from the screens. Chrome doing the latter left a window drawn at 1x and scaled up after the external 6K screen was unplugged.
- custco supports more of the protocols the user's apps speak, picked from a comparison of the apps in custco's log with what custco advertised: primary selection, pointer constraints and relative pointer, xdg-foreign, single-pixel buffers, xdg-toplevel-drag, tablets, the system bell, content type, toplevel tags, and blur behind surfaces (`ext-background-effect` and KDE's blur protocol). The protocols from that comparison that weren't added are written up in `follow-ups/`.
- custco supports the frame pacing protocols from that comparison too.
- custco supports the presentation-time protocol (`wp_presentation`), so apps like Chrome can time their frames to the screen. The user's panel is 120 Hz, and scrolling in Chrome should feel like it.
- custco supports the xdg-activation protocol (`xdg_activation_v1`), which lets apps ask for a window to be brought to the front.
- A window can grab the user's attention the standard Wayland way, if there is one, and custco implements it.
- custco supports the data-control clipboard protocols (`ext-data-control` and `wlr-data-control`), so copying a password from 1Password works.
- The user wants to be able to type Japanese into their WhatsApp PWA in a custco session. custco does its part of making input methods work.
- An activation token only works when it's made with an input serial no older than the keyboard's last change of focus, so a background app can't raise itself. With nothing focused, any token with a serial works. A token lasts 10 seconds and is good for one activation, and a request without a valid token is ignored. custco's own spawns (Win+Enter, Win+Space) don't hand out tokens.
- Clicking a notification brings the app's window to the front. For that, custco honours an activation request that arrives shortly after a click on the shell (a notification toast, the bar or one of its popups) whatever is wrong with its token: within that time window any raise is allowed, whether the token's serial is stale or it has no serial at all. This applies only when the user has just clicked a layer-shell surface that sits above the windows, and one click allows one activation. Clicks on the wallpaper don't count. It can be made more restrictive later, once more apps support the proper protocol.
- There's no global switch that accepts every stale token, the way niri's `honor-xdg-activation-with-invalid-serial` does, since that lets any app raise itself at any time. A per-app allow-list in the config may be wanted later, but isn't built for now.
- custco supports the xdg-toplevel-icon protocol (`xdg_toplevel_icon_v1`), which lets apps set their windows' icons, and logs enough to know when apps are setting icons.
- The icons that apps set for their windows this way are used in the layout bar and the Alt+Tab switcher.
- An app's unread count shows as a badge on its icon in the task bar, as it does under Plasma, for apps like Telegram that announce one. On the slim task bar the badge is at the right side of the button rather than on top of the icon. custco listens for the D-Bus signal apps use for this (`com.canonical.Unity.LauncherEntry`), since Wayland has no protocol for it.
- custco supports the wlr-foreign-toplevel-management protocol, so programs like Quickshell that are interested in which windows the user focuses are notified.
- custco logs when a client disconnects, with the reason, so the log can say directly why an app lost its connection.
- custco logs when it rejects an activation token and when it accepts one because of a click on the shell, since rejecting silently made this hard to diagnose.
- As the root compositor, custco times each frame from how long drawing actually takes, starting just that long before the next vblank, rather than a fixed share of the frame. It only redraws when something has changed, lined up with the screen's vblanks, rather than on a timer while idle.
- The time set aside for drawing is steadier than it first turned out on the real session: a bigger margin is left after a draw, where a frame missed its vblank is remembered for much longer than a few seconds so the same limit isn't found again by missing it, and a slow draw only counts for as long as it's remembered rather than until many frames have given the time back.
- A running custco has a profiling mode for its frames that's turned on from outside, without restarting it: a client connects to the socket custco already has, asks for the data, and receives it over that socket for analysis. With no client asking there's no overhead, in performance or in the log.
- custco has a watchdog thread that notices when its event loop is stuck, and makes that easy to debug afterwards. It doesn't go wrong when the system goes to sleep and the like.
- Programs started from a custco session get the system's time zone. Flatpak apps such as Slack don't show times in UTC because the session wrapper's capabilities cost custco its `TZDIR`. The NixOS session wrapper puts it back, since the wrapper is the NixOS-specific part; custco's own code doesn't.

### Screen capture

- custco supports both wlr-screencopy and ext-image-copy-capture, for whole screens.
- Screen sharing from browsers and apps goes through xdg-desktop-portal-wlr, with `fuzzel --dmenu` as its picker for what to share.
- A single window can be shared as well as a whole screen. The window picker is the simple one: windows are listed in the same fuzzel picker as the screens, rather than in a picker custco draws itself.
- The flake exports a NixOS module that sets up the custco session and the portals screen sharing needs. The user's system config imports it, and the test VM imports the same module.
- Logging out of custco and back in restarts the user services that belong to the graphical session, the portals among them, so a new session never runs on ones left over from the last.
- Any client can capture the screen, since a client asking to capture can't be reliably identified. Instead, a thin red border round the edge of a screen shows while it's being captured, and for about 2 seconds after the last captured frame.
- Captures show exactly what's on screen, custco's own transient visuals included (resize grab targets, the orange scroll-move title bar, the switcher, prompts). The one exception is the capture border, which is left out of captured frames. The cursor is included only when the client asks for it.

### Screenshots

- Basic screenshot functionality is built into custco, invoked by Print Screen.
- The screen dims, and the user drags the mouse to highlight a region of the screen. Releasing the drag takes the shot.
- While dragging, the cursor shows a crosshair and the pixel dimensions of the screenshot.
- Holding Space while dragging translates the current box.
- Instead of dragging, Super+click on a window screenshots the whole window. That works when the window is partially obscured.
- While Super is held, moving the mouse over a partially obscured window temporarily renders it on top, so its contents can be seen, without actually raising the window. When the mouse moves over a window that's in front of the obscured one, the temporary preview disappears.
- Screenshots are placed in `~/Screenshots`, which is configurable in the config file.
- A screenshot also ends up in the clipboard.
- Taking a screenshot sends a notification.

### Process

- `INTENTS.md` stores all of the user's decisions and the things they said they want, including a log of changes, and no agent-made decisions. `CLAUDE.md` indicates this.
- `follow-ups/` holds a Markdown file per piece of future work to keep track of. When one has been implemented, its file moves to `follow-ups/done/`, its status line says when and in which commit, it gets a "What shipped" and a "Left out" section with the original write-up kept below, and anything left out that's still wanted gets its own follow-up. `CLAUDE.md` describes all this.
- Open follow-ups: saved layouts, better visuals for the resize handles, adjustable screen splits, built-in brightness for external monitors, custco as its own portal backend, screen brightness from the ambient light sensor, remembering a window's size on each monitor, the Wayland protocols the user's apps speak that custco doesn't yet, checking the frame pacing protocols on the real session, a central window store, first-class workspace kinds and decoupled window stacking, splitting `Core` and `Shell` layers, a live-reloadable shell architecture, and the phased sequencing plan for those architectural refactors.
- Done follow-ups: Alt+Tab, config file reloading, maximize and fullscreen, custom acceleration curves per input device, support for the wp_viewporter protocol, replacing winit in nested mode, screen capture, toggling whether a window is always on top, a window list, a shared async icon cache, unifying the per-frame rendering pipeline across backends, and reorganizing the flat module layout and splitting `config.rs`.
- `follow-ups/` also holds a dated record of the survey of what mutter and niri support that custco doesn't, to refer to later: `follow-ups/2026-11-09-mutter-niri-comparison.md`.
- All pushes go to `main`, unless the user specifies otherwise. `CLAUDE.md` says so.

## Change log

### 2026-11-04

- Created the repo `puntium/custco`.
- Set up `INTENTS.md` as the record of user decisions, with `CLAUDE.md` pointing to it.
- Set the project goal: a custom Wayland compositor/shell in Rust using Smithay.
- Set the git author email to `self@puntium.me`.
- Chose Nix facilities for dev dependencies and the toolchain.
- Chose testing within a nested Wayland session, for both agents and the user.
- Chose the GLES renderer for now.
- Asked for a basic implementation: Win+Enter opens a new Ghostty window, and windows float with title bars and can be dragged around.
- Relaxed the Ghostty key: it can be a different key sequence, because it's just for testing.
- Asked for corner and edge drag resize, with grab targets that appear and fade in as the mouse gets close to them.
- Asked for Quickshell support in custco.

### 2026-11-05

- Asked for keyboard window movement, starting with stateful Win+arrow snapping to halves and quarters with 10px of margin.
- Chose Ctrl+Shift+Win instead of Win as the modifier when custco runs nested.
- Changed the nested modifier from Ctrl+Shift+Win to Ctrl+Alt+Win.

### 2026-11-06

- Asked for custco to be able to run as the root compositor in a Wayland session.

### 2026-11-07

- Asked for a QEMU-based nested test space to play with.
- Asked for the test VM to run Quickshell with a sample configuration on startup.
- Asked for custco to resize along with the test VM's window.
- Asked for resize grab targets to grow out from their center as the mouse approaches, in addition to fading in.
- Asked for resize grab targets to be about 20% thicker.
- Asked for the mouse cursor to change when the mouse is in the zone to start a resize.
- Clarified that resize grab targets should grow in thickness away from the window's center, not in length.
- Asked for the corner target to start appearing while the pointer is still on a side bar heading towards it, to avoid an abrupt swap between the two.
- Asked for two-finger scrolling that starts over a window's title bar to move the window around the screen.
- Asked for the title bar to turn orange while a two-finger scroll is moving the window.
- Clarified the orange title bar: it shows whether a two-finger scroll would move that window right now, not only while one is moving it.
- Asked for an experiment where windows moved against a screen edge squeeze up against it, never going off the edge, shrinking along the push and growing perpendicular to it to keep their area.
- Limited squeezing to the left and right edges of the screen, not the top and bottom.
- Asked that a window growing taller from a squeeze not grow off the top or bottom of the screen.
- Asked that scrolling a window not put its bottom edge off the bottom of the screen, so a window squeezed against a side near the bottom grows upwards.
- Asked for a nested custco to ask the outer compositor (niri) to inhibit its keyboard shortcuts.
- Dropped the nested special case for shortcuts: window snapping uses Win, not Ctrl+Alt+Win, when nested too.
- Asked for more stylish title bar designs, and picked the neo-brutalist "Slab" mockup as the favourite direction so far.
- Chose the "Swatch" variant of Slab, minus the hard shadow, with whole slashes only, the process name in the bar, and slashes that look cut into the bar.
- Asked for the slashes' shadows and highlights to be tinted from the bar's colour, and for a close button in the title bar's corner.
- Asked for the close button's X to be engraved like the slashes and a bit thinner, and for the Swatch title bar to be built into custco.
- Asked for windows like Chrome, which draw their own title bar, not to get custco's title bar.
- Asked for the title bar's process name to be just the basename of the first part of the command.
- Asked for custco to support keyboard shortcut inhibition for its own clients, so it works when custco runs inside custco, with Win+Escape as the escape switch.
- Asked for a confirmation step before Ctrl+Alt+Backspace quits custco when it's the root compositor.
- The user wants to start using custco as the root compositor on their account, as a session choice in GDM.
- The user decided custco gets a KDL config file like niri's, starting with `spawn-at-startup`.
- Reported that two-finger window dragging goes backwards as the root compositor, and asked for it to be corrected to the direction it had nested.
- Asked that two-finger dragging always move the window along with the fingers, natural scrolling or not, with no case where it goes the opposite way.
- Reported that click-and-drag on the touchpad mostly fails with custco as the root compositor, while tap-and-drag works, unlike in niri.
- Asked for clickfinger mode to be hardcoded for any touchpad custco sees.
- Asked whether a custom protocol could tell a nested custco the host's scroll direction, and chose the standard `wl_pointer.axis_relative_direction` event instead: root custco sends it, nested custco listens for it on its own connection to the host.

### 2026-11-08

- Asked for a `follow-ups/` directory for future work, described in `CLAUDE.md`, with the question of replacing winit in nested mode as its first entry.
- Reported that the Caps Lock to Ctrl remap stopped working with custco as the root compositor, and asked for custco to pick the keymap up the way niri does.
- Asked for a config option for the terminal command, for the terminal binding to move from Alt+Enter to Win+Enter, and for a Win+Space binding that opens a launcher set by a new config option, defaulting to fuzzel.
- Asked for the volume keys and screen brightness keys to work.
- Asked for the brightness keys to control the screen the mouse is on.
- Asked for the config file to be able to give one command, with placeholders for the desired brightness level and the monitor's identifier, that custco runs to carry out a brightness change.
- Chose a placeholder for the change (up or down by a step) over one for the desired level, so the command reads the current brightness itself.
- Asked for custco to fall back to changing the brightness itself through logind when the config file gives no brightness command.
- Said that custco should eventually have built-in brightness logic for external monitors of different types, with basic control enough for now.
- Asked for a follow-up on built-in external-monitor brightness, noting that the Pro Display XDR already works in other accounts through special utilities, and custco needs to replicate some of that.
- Asked for the config file to be reloaded automatically whenever it changes, with config-controlled things kept relatively small and built to be reconfigured on the fly, and a parse and validation step with an error channel before anything is applied, applying the new config only when both succeed fully.
- Asked for a notification when the config reloads successfully, but only when custco is the root compositor.
- Asked for a double click on a window's title bar to maximize it, with a transition animation.
- Asked for maximized windows to keep the same margin as Win+arrow snapping.
- Asked for follow-up write-ups for config file reloading, custom acceleration curves per input device, Alt+Tab, saved layouts, better visuals for the resize handles, adjustable screen splits, maximize and fullscreen, and a window list.
- Started on Alt+Tab: it switches between windows rather than apps, with a popover that's a horizontal list of the windows' icons, the chosen window looking normal and the rest faded and desaturated, with a transition between the two looks as the user tabs along. Asked for a prototype to test in a nested session.
- After trying the prototype, asked for the unselected windows to be transparent rather than just faded, to make the selection pop more.
- Asked for the currently selected window to be temporarily drawn on top of all the other, transparent windows while the switcher is up.
- Asked for a convention for follow-ups that have already been implemented, and adopted the one proposed: done follow-ups move to `follow-ups/done/` with a done status, a note of what shipped and what was left out, and the original write-up kept.
- Asked for Super plus two-finger scrolling to move a window from anywhere on it, in addition to two-finger scrolling from the title bar.
- Asked for Super plus click-dragging to move a window from anywhere on it too.
- Asked for custom touchpad scroll factors per app in the config file, to even out the different multipliers apps use, and asked what the most stable way to identify an app is.
- Started on maximize and fullscreen. Chose Win+Up to maximize an unsnapped window, no shortcut for fullscreen so that it's only app-driven, and for minimize requests to hide the window with Alt+Tab bringing it back.
- Asked for a follow-up on supporting the wp_viewporter protocol, which mpv needs to open a window.
- Asked for maximizing and unmaximizing with Win+arrows to glide like the double click does.
- Started on custom acceleration curves per device: asked for a way to list the device names custco can match against, in a way that survives restarts, and a config file format for a custom curve.
- Asked for the touchpad on their own machine to move the pointer less at the start of a movement, so small precise movements are easier, like on macOS.
- Asked for two fingers coming back down on the touchpad to stop an app's kinetic scrolling, as GNOME and niri do, by finding out how they do it and doing the same.
- Reported that dragging a corner grab target anywhere but the very corner gave a side resize, and asked for a drag from anywhere on the corner target to resize from the corner.
- Asked for a scroll factor per input device in the config file.
- Asked whether devices can be identified more precisely than by name, and chose adding the vendor:product ID as `id=` next to the name in device blocks.
- Asked for moving a window, both squeezing it against a side and moving it to the bottom edge, to keep the same margin as snapping and maximizing, and for that margin to be set in the config file.
- Asked for the wp_viewporter follow-up to be implemented.
- Asked for a consolidation pass on `INTENTS.md`: Current intents regrouped by topic with overlapping entries merged, and the change log's repeated 2026-11-07 headings merged into one, with nothing the user asked for dropped.
- Asked for a follow-up on supporting a screen capture protocol.
- Reported that moving and squeezing windows kept the margin from the sides and bottom but not from the top, where windows went right up against Quickshell's bar, and asked for the top to keep it too.
- Asked for every Win+arrow snap to glide the way maximizing and unmaximizing do, with one generic function doing the transition.
- Asked for a more sophisticated way to animate a window's contents during a glide, and chose a crossfade from a snapshot of the old contents to the new ones, starting once the app has drawn at the new size.
- Asked for the follow-up on replacing winit in nested mode to be implemented.
- Started on screen capture. Chose both wlr-screencopy and ext-image-copy-capture, whole screens only for now; xdg-desktop-portal-wlr with a fuzzel picker for screen sharing; captures showing exactly what's on screen; and, since a capturing client can't be reliably identified, open capture with an indicator rather than a permission prompt. The indicator is a red border round the captured screen, shown while capturing and for about 2 seconds after, and left out of the captures themselves.
- Chose a NixOS module exported from the flake, imported by both the user's system config and the test VM, as the way the portal setup for screen sharing reaches the system.
- Asked for a follow-up on custco implementing the screen sharing portal backend itself, in place of xdg-desktop-portal-wlr.
- Reported that scrolling in Chrome feels nowhere near the 120 Hz their panel can do, and asked for presentation-time support to be added once it turned out to be missing.
- Asked for custco's repaint scheduling to be rebuilt: draw timing learned from how long drawing takes rather than a fixed 60% of the frame, and no repainting on a free-running timer while idle, with repaints lined up to vblank.
- Asked for every kind of touchpad tap to click to be off by default (one finger, multiple fingers, and tap-and-drag), with a config option to turn it on.
- Asked whether the laptop has an ambient light sensor that could drive automatic screen brightness, and asked for a follow-up on it.

### 2026-11-09

- Reported three cursor problems: the cursor is too small on a 2x screen, it gets huge over Ghostty and is small elsewhere, and hovering some Quickshell elements shows an old-school pointing finger rather than a standard cursor. Asked for them fixed, and chose 36 as the cursor size.
- Asked for clamshell mode: with an external screen and the lid closed, only the external screen is on; opening the lid turns the built-in panel back on too; unplugging the external screen puts the laptop to sleep. Asked for custco to do whatever compositors usually do for this.
- Asked for custco to detect at startup when logind's lid settings, `HandleLidSwitchDocked` in particular, would get in the way of clamshell mode, and to log it.
- Reported that screen sharing from Chrome fell back to its tab picker. It turned out the portal was still the one from before the system switch, even after logging out and back in. Asked for that to be fixed, so the session's services restart with each login.
- Asked whether natural scrolling for the mouse was already a config option, and, since it wasn't, for it to be added and made the default.
- Asked what a simple window picker for screen recording would take, and asked for the fuzzel version to be implemented: windows offered in the existing fuzzel picker, alongside the screens.
- Asked for xdg-activation to be made to work.
- Accepted the rules proposed for when an activation token works: the focus-stealing guard, the 10 second single-use lifetime, silently ignoring requests without a valid token, and no tokens for custco's own spawns.
- On first running custco docked, found the external mouse far too sensitive and asked for it to be turned down.
- Found the external mouse still slightly too fast, then found small movements too sensitive, and asked for its acceleration curve to be tweaked.
- Asked for a survey of the major features mutter and niri support that custco doesn't yet.
- Asked for the whole comparison to be recorded in a dated document in `follow-ups/`, to refer to later.
- Reported that Chrome's picture-in-picture window doesn't stay on top the way it does on other platforms, and asked whether custco was missing something.
- Asked for an always-on-top tier of windows, and for a config file section listing window-matching patterns (by title, optionally app ID, and optionally a regex on the command) whose matched windows get properties applied when they appear, always on top being one of them. Being always on top is a dynamic property of the window.
- Asked for a follow-up on a mechanism to toggle whether a window is always on top.
- Reported that clicking a notification doesn't bring the app's window to the front, and asked for custco to honour an activation request that arrives shortly after a click on the shell (a notification toast, the bar or one of its popups) even when the token's serial is stale. Such a token is accepted only after a click on a layer-shell surface above the windows, one click allows one activation, and wallpaper clicks don't count. This changes the earlier rule that a stale-serial token never works.
- Ruled out a global flag like niri's that accepts every stale token, and put off a per-app allow-list in the config.
- Asked for custco to log rejected activation tokens, and ones accepted because of a shell click, where both used to be silent.
- Reported that windows can end up too wide, too tall or both for the screen, and asked for windows that are too large to be downsized automatically to fit within the available space.
- Reported that new windows are sometimes placed with their bottoms already off the bottom of the screen, and asked for that to be avoided.
- Asked for a follow-up on windows remembering their size on each monitor, so that a window made bigger on a bigger monitor restores, while it's being dragged back to the original monitor, to the size it had there.

### 2026-11-10

- Widened what a click on the shell allows: within the time window after it, any raise is allowed, "token or not", so a token with no serial works too, where only stale-serial ones did. To be made more restrictive when more apps support the proper protocol.
- Reported that the `browser-picker` window opens in the middle of the screen on other desktops but not in custco, and asked for whatever lets apps say where they go to be implemented.
- Decided against special-casing unresizable windows for now, as too coarse a signal, and asked for windows with a parent to be placed by their parent instead.
- Asked for the mouse to work in the Alt+Tab icon display: clicking an icon raises its window, and moving the mouse over an icon selects and temporarily raises it, but only when the mouse actually moves, so a mouse that happens to be sitting over the popover doesn't select anything.
- Asked for a modal window with no parent, which is what the `browser-picker` window is, to open centred on the current screen, after confirming that custco didn't do that.
- Asked whether a modal window should block input to its parent. After hearing that apps do that themselves and that the gap was stacking, asked for mutter's handling to be verified and then implemented: a window with a parent stays above it, and clicking or switching to a window with a modal dialog raises and focuses the dialog.

### 2026-11-11

- Asked for a prototype of a workspace system built on 'layouts' instead of traditional workspaces: every window is in every layout but visible in only some, with its own visibility and position in each; switching layouts hides, shows and moves windows, animated; Super+1, 2, 3 and so on switch layouts and Super+Tab switches them in most-recently-used order.
- Asked for a task bar at the bottom for now, showing all the windows with the ones visible in the current layout prioritized. A click on an entry raises and focuses a window that's visible in the current layout, and otherwise switches to the layout where the window was most recently used. A Super+click removes a visible window from the current layout, and makes one that isn't in it visible there.
- Asked for the prototype to be run nested to try out.
- Reported that Quickshell was messed up after resizing the nested session, and asked why.
- After trying the prototype, asked for the reordering of the task bar's buttons to animate when switching layouts; for 4 layouts to be shown to start with rather than 9, with a + button to create a new one; and for the task bar's buttons to have slightly less padding, slightly thinner borders and more padding around the icon.
- Asked for task bar buttons that are animating to a new position to fly in front of the stationary buttons, not behind them.
- Asked for more to happen when hovering over a window with Super held, in addition to the window moves: a button in the middle of the window that toggles whether it's always on top, and zones along the edges, 15% in from each edge, where a click-drag or a two-finger swipe starts a resize. This is the toggle that was written up for later on 2026-11-09. Asked to test it in a nested session.
- Decided that whether a window is always on top is a per-layout state.
- After trying it, changed the resize zones from 15% to 10% in from each edge, and asked for them to be a more orange-ish colour, to match the title bar's treatment in this state.
- Asked for the zones not to overlap the title bar on the top side, and for them to have at least some reasonable minimum thickness, suggesting 100px.
- Asked for a minimize button next to the X button in the title bar, which removes the window from the current layout, and for the protocol that tells self-decorating windows to offer a minimize button to be implemented.
- Changed what an app asking to minimize itself does: it behaves like custco's own minimize, removing the window from the current layout only, where it used to hide the window everywhere with Alt+Tab bringing it back.
- Asked for a minimize option in the Super-hover UI in the middle of the window.
- Asked for Alt+Tab to list windows the same way the task bar does: prioritize the current layout's windows, then show the other windows.
- Asked for a split divider in the Alt+Tab popover between the current layout's windows and the others.
- Reported that a command launched from a terminal in one layout, when it takes a while to show a window, has its window added to whichever layout is up by then. Asked for the window to be shown in the layout that was up when the command was started.
- Reported that copying a password from 1Password doesn't work, and asked for the data-control protocols it needs to be implemented.
- Asked for basic screenshot functionality: Print Screen dims the screen and a mouse drag highlights the region to capture, taken on release; the cursor shows a crosshair and the screenshot's pixel dimensions while dragging; holding Space while dragging translates the box; Super+click on a window screenshots the whole window, partially obscured or not; while Super is held, a partially obscured window under the mouse is temporarily rendered on top without being raised, until the mouse moves over a window in front of it; screenshots go in `~/Screenshots`, configurable in the config file.
- Asked for screenshots to end up in the clipboard as well, and for a notification to be sent when one is taken.

### 2026-11-12

- After living with the layouts prototype for a day, said the task bar and layout implementation doesn't work, and set out a new model aimed at more automated window layout. Each app except terminals gets its own layout when launched, where its window is sized from a preferred size setting in the config file: maximized if the screen is too small, otherwise centred as close to the target as possible. Windows can be summoned from other layouts into the current one for a side by side, while still living in their own layout.
- Replaced the task bar at the bottom with a list of layouts, each showing its number, its primary app and something like "(+1)" for summoned windows. It adapts to the screen, double height with large icons on a 5K or 6K display and smaller on a 13 inch laptop; entries can be clicked, show which Super+number calls them up, and can be reordered, which renumbers them. This replaces the task bar intents from 2026-11-11: the list of all windows with the current layout's first, the animated reordering of its buttons, the 4 layouts to start with and the + button, the button padding and borders, and what clicking and Super+clicking an entry does.
- Made terminals a special case, optimized around Ghostty for now: Super+Enter in a non-terminal app's layout adds the terminal to the current layout as a smaller "sub" window, with the windows rearranged automatically, rather than creating a layout for it. Asked for Super+Shift+Enter to create a new layout where a terminal can be the primary app.
- Said that closing a window outside its primary layout shouldn't kill it, and that closing it in its primary layout should really close it, without knowing whether that's possible or how it works with apps that draw their own title bar.
- Settled the open questions on the new model: layouts are per window; when a primary closes with other windows left in its layout, promoting one of them is fine for now; Super+1 to 9 for the first nine layouts, with the rest by click and Super+Tab; strictly automatic layout to try for now, rather than manual moves sticking; summoning through a Super+S type-ahead and through Super+click on the layout list; and reordering the list by dragging.
- Asked for a Chrome window's hand-set size to be written into the config as its preferred size.
- Reported that a resized window keeps snapping back to the automatic layout without anything being switched, even on pressing Enter in a terminal, and asked for that to be fixed.
- Asked for a display of a window's size while it's being resized, to read sizes off for the config.
- Renamed the minimize button in the Super-hover UI to "Remove", with an icon to suit.
- Asked whether custco can tell which profile each Chrome window runs under, and for the layout list's titles to include the profile name if possible.
- Asked whether desktop files could launch the different Chrome profiles explicitly, instead of custco working the profile out from Chrome's session files.
- Asked for window rules to be able to match on a class and specify what the title in the layout list should be.
- Asked why the Slack window's icon isn't Slack's, and for SVG icon support to be added.
- Asked for the open Ghostty window's hand-set size to be written into the config as its preferred size.
- Asked for the Slack window to be set to 1700x1300.
- Asked for the Signal window to be set to 1500x1200.
- Asked whether a `--list-windows` flag could be a security issue, then asked for it: read-only, leaving out command lines, and including each window's pid.
- Asked for the open Signal window to be called "SIGNAL (WORK)" in the layout list, through a layout title in the config.
- Said the name given for Signal should replace the "ELECTRON" part of its layout list entry, not the title under it.
- Asked whether KDL has comments, and for settings the running custco doesn't support yet to be added to the config as comments.
- Removed the resize grab zones that appeared along a window's edges while holding Super, since the new layout mechanism requires much less manual sizing, and asked for their code to be removed to simplify.
- Asked for the Super hover to also show the current window size.
- Asked for webmux's window to have a preferred size of basically the whole free area of the screen.
- Asked for a "minimum size" hint for windows, like a terminal where under 80 characters is really painful: `minimum-width` and `minimum-height` attributes in the window rules, with the layout algorithm changed to try to account for them.
- Said the "Signal (Ken)" profile's window was being named "SIGNAL (WORK)" by the Signal rule, and asked for a way to tell the two profiles apart, suggesting a class parameter since Signal is an Electron app.
- Asked why the bar can't show Spotify's icon, and for the fix to be added: looking a window's desktop file up by `StartupWMClass` when none is named after its app ID.

### 2026-11-13

- Hit Fn+Escape on the HHKB in a custco session and the machine shut down, where a GNOME session suspends. Asked for nothing to happen instead.
- Switched Alt+Tab to a pure window MRU. Listing the current layout's windows first broke switching back and forth between windows from different layouts, which is the most common case.
- Reported the automatic layout breaking on a big screen: with room for three terminal windows side by side at their preferred sizes, the second and third were stacked in the second column. Asked for the large, wide screen case to be handled better.

### 2026-11-14

- Said they want to type Japanese into their WhatsApp PWA, and asked what the compositor's part in input methods is, what to install on the system, and what custco would need to implement.
- Asked for custco's part of input method support to be implemented.
- Asked whether Wayland has a standard way for a window to grab the user's attention, and for it to be implemented if so.
- Asked for the layout bar's numbers to have a more subdued colour behind them, and to be highlighted only when a window from that layout is asking for attention.
- Asked for Super+0, for one more layout slot.
- Asked for a Super+Tab layout switcher UI like Alt+Tab's: each layout's icon and title with a zoomed-out preview of its windows, in most-recently-used order, with the strip sliding leftwards under the current selection as Tab is pressed.
- Asked for a way to search for windows with a type-ahead, on Super+/. A window that appears in multiple layouts has the most recently used layout take precedence, but both appear.

### 2026-11-16

- Docked the machine with a custco session running, and lost the Quickshell bar and every open window. After hearing that a screen which appeared and went away again within milliseconds had disconnected every app, asked for custco to be made more robust to a quickly changing screen topology, with the change suggested: a screen that goes away is withdrawn from apps first and only removed for good a little later.
- Asked for kagami's windows to have a preferred size in the config of exactly 4K at 2x scaling.
- Asked for a rule that makes the Chrome app that was open, Claude's, prefer a size of 1400x1400.

### 2026-11-17

- Plugged into a smaller monitor at work, found the layout gets weird when a window's preferred size doesn't fit, and asked that a preferred size that fits in only one dimension be used for that dimension, with the other dimension maximized. This changes the earlier rule that a window is maximized whenever the screen is too small for its preferred size.
- Docked again and reported apps losing their connection to custco. The log showed Chrome crashing as a dock connector's screen was lit and gone 17 ms later. Asked for both changes suggested: a screen isn't announced to apps until it has stayed connected for a short settle time, and custco logs client disconnects with their reason.
- Explained that the system has a workaround that removes certain interfaces after they show up, because the wrong modes get picked on 5K and 6K monitors, and asked whether custco could recognise those monitors itself. Asked whether the log shows what custco sees of monitor changes, and for the missing parts to be added: per-connector state changes with the monitor's identity, modes and tile information, and a reason on every screen turning off.

### 2026-11-20

- Reported that the Alt+Tab popover overflows when there are too many windows, so the selection can't be seen. Asked for it to take up to 80% of the screen's width and wrap the icons into a second and third row.
- Asked for Alt+Tab to show the window of the currently selected icon, previewing the switch to another layout when the window is in one, with the selected window shown normally and the others recessed.
- Asked whether Wayland has a standard way for apps to communicate badge counts or draw badges on dynamic icons, and which open apps use frameworks that set a window icon. Asked for custco to implement the xdg-toplevel-icon protocol, with enough logging to know when apps are setting icons.

### 2026-11-21

- Asked for the icons that apps set through xdg-toplevel-icon to be used in the layout bar and the Alt+Tab switcher.
- Asked for the Alt+Tab popover to have a minimum width, so the window title isn't cut off when there are only a few icons.
- Asked whether there's a standard way, such as a Wayland protocol, for programs like Quickshell to be notified of which windows the user focuses. On hearing it's wlr-foreign-toplevel-management, which custco didn't have, asked for it to be built.

### 2026-11-22

- Said they're looking for an architectural change that lets custco be iterated on without restarting a running session all the time, without sacrificing performance, and asked for options.
- Said the whole point of that is tweakable behaviour on their main desktop, so the swappable part is loaded dynamically in the daily session. Asked whether a core plus reloadable shell split would also allow adding new Wayland protocols on the fly.
- Asked whether custco can tell when a tab is pulled out of Chrome's tab bar into a new window. Then asked for custco not to always have to create a new layout when a new window appears, with this as one of the cases: a window made by tearing a tab off a Chrome window appears in the same layout rather than getting its own, the same as Super+Enter opening a Ghostty in the current layout. Said each layout needs to track which window is the "main" window and which are secondary. This changes the earlier rule that every top-level window gets its own layout.
- Tested tearing tabs off in a nested session and said it looks good. Reported that no image follows the cursor while the tab is outside the tab bar, and asked whether Chrome provides one and for it to be drawn if so.

### 2026-11-23

- Asked for a way for weblet to tell custco that a window wants to be a sub window of a layout, and agreed to the one proposed: a protocol of custco's own, where an app says so before the window first appears and can name another of its windows to join the layout of, with the layout its command was started in as the fallback. The ticket form, for naming another program's window, is left for later.
- Showed the layout list on the XDR 6K screen with 19 layouts, where the numbered entries had already dropped their titles, and said it gives up on showing titles too quickly. Asked for less space between the buttons, a slightly smaller icon, a little corner tag for the numbered layouts' numbers, and a taller font that fits more in a narrow space, like the Iosevka used in Quickshell. Said the text labels should show for as long as they can.
- Didn't love how the corner tags still sometimes cut into the icon, and asked to explore other designs for the numbering. From the six mocked up, chose to try the tag in the top-right corner.
- Tried the top-right tag: it fixes the issue, but they don't love it either. Asked for more mockups: no per-app swatch colours, just one consistent background colour for inactive layouts and one for the active layout, with a large digit in a lighter colour behind the layout's title, the way a video game might present it, so that it's almost part of the button's background.
- From the new mockups, liked the one with the large digit on the right, except that the digit should fit entirely within the button, and all the inactive buttons should look the same. Asked for the mockup to be updated.
- Asked for the large-digit design to be built, with the "+1" dropped altogether, the thick bottom edge on the currently highlighted layout's button dropped since the different colour makes it obvious, and the layout button's default background colour, the bar's, and the active button's all configurable in the config file. Asked to see it in a nested instance.
- Tried the built version in a nested session, said it looks good, and asked for it to be committed and pushed.
- Set a bigger direction: custco becomes a hybrid with three kinds of workspace. One special workspace behaves like a normal desktop (task bar at the bottom, freely floating windows, sizing shortcuts, new windows on the same screen, no custco-style layouts), as the backwards-compatible home for normal desktop apps. A second kind houses a full screen view into another system, like kagami or a full screen VM. A third kind is automatically managed, like today's layouts, and only admits apps explicitly, starting with terminals and eventually weblet, with each window a single type of thing and no internal sub-navigation. Not fully defined yet. Which of the existing layout intents carry over hasn't been said.
- Settled some of it. There's a single desktop workspace and many full screen views. Every window that isn't explicitly managed goes to the desktop workspace, Chrome, Slack and Signal included, which changes the rule that each app gets its own layout. Managed apps declare themselves through a protocol, with terminals excepted to start with. Terminals can be on the desktop too, with a different terminal like kitty installed to tell them apart. The task bar is built into custco, and the layout bar goes, with its styling kept for the task bar. Minimize on the desktop is a normal minimize. A full screen view covers everything, with no task bar, but leaves the Quickshell bar and the title bar showing.
- Left undecided how the managed kind is divided up and navigated: probably a layout per task or workstream, and either one flat Super+Tab list or sub-navigation within the managed view.
- Tried the hybrid in a nested session and asked for it to be committed and pushed.

### 2026-11-24

- Asked why Telegram can show its unread count as a badge on its task bar icon under Plasma but not under custco, and whether there's another protocol custco could support. On hearing that it's a D-Bus signal (`com.canonical.Unity.LauncherEntry`) rather than a Wayland protocol, and that custco could listen for it and draw the count on the app's icon, asked for that to be implemented.
- After hearing that on the slim task bar a badge covers most of the small icon, asked for it to be drawn somewhere else there, like on the right side of the button, instead of on top of the icon.
- Asked for the desktop workspace to remember how windows were positioned on each monitor, so that plugging and unplugging monitors puts windows back at their remembered positions and sizes: for each screen, the last size and position each window had there, assuming screens can be identified in a stable manner. The main use case is the laptop in clamshell mode, plugged into the XDR at home and an Apple Studio Display in the office.
- Asked for the full screen view rule for kagami to be added to the config.
- Reported that kagami in grab mode swallows Super+1, which is needed to navigate back out of a full screen kagami. Asked for custco to handle the Super+number keys even when grabbed, unless there is nothing to switch to, in which case they can go to the app.
- Asked for the title bar not to be drawn on kagami, or probably other full screen apps, since it only offers things like maximize, which make no sense for something that's already full screen. This changes the earlier decision that a view's title bar stays showing.
- Asked for a window rule that allows direct specification of an icon, after finding that the personal Chrome's own desktop file and icon didn't show in the task bar because Chrome sets its windows' icons itself. Raised the worry that a simple override would hide the icons of apps that redraw theirs as their status changes, and said the other approaches, such as decorating the app's icon, are to be considered later.
- Asked for a custom window finding feature on Super+/ that isn't fuzzel: a grid of thumbnails of the windows, most recently used first, where typing hides and collapses the windows that don't match. This replaces the fuzzel type-ahead Super+/ had. Asked to test it in a nested session.
- Tried the window finder in a nested session, said it looks good, and asked for it to be committed and pushed.

### 2026-11-25

- Reported a Chrome window rendering at what looks like 1x scaled up after unplugging from the external 6K screen, and asked why, how to fix it, and whether a UI could make a window reset its notion of the scale. Of the options given, chose offering `wp_fractional_scale_v1`, so Chrome takes its scale per window from custco.
- Asked for a look through the custco log for the apps in use, and which Wayland protocols they use that custco doesn't implement. From the answer, asked for the first set to be added (primary selection, pointer constraints with relative pointer, xdg-foreign, single-pixel buffers, xdg-toplevel-drag, tablets, the system bell), along with the content type manager, the toplevel tag manager and blur, and for the others to be written down as a follow-up.
- Asked which protocols were left from that survey, and for the frame pacing ones to be implemented.
- Asked for the frame pacing work to be committed and pushed, to launch the `viber` session with it and test, and for the things to test to be written up as a follow-up.
- Asked for help testing the frame sync behaviour on the running root session. When the tests showed full-rate Vulkan clients reaching about 98 fps on the 120 Hz panel, asked how to fix it, and then for the fix to be committed and pushed with the findings so far written into the follow-up.

### 2026-11-26

- Came back with the build that has the vblank fix running. After the second round of checks showed the time set aside for drawing moving about, asked for the three tweaks suggested for it to be implemented, and for a profiling mode that can be enabled dynamically on a running process: if there's a special socket already, a client connects to it, asks custco to turn the data on and receives it across that socket for analysis, with no overhead in performance or log spew otherwise.

### 2026-11-27

- Asked for the pacing changes and the frame profiling mode to be committed and pushed.
- After the `viber` session froze with a dead mouse and keyboard, which turned out to be custco deadlocking as a popup's grab ended, asked for the fix, and for a watchdog thread to make such a hang easier to debug next time, one that doesn't mess up when the system goes to sleep.
- Asked for a pass on code maintainability, with a group of subagents looking for cleanups: dead code, and abstractions pulled out for repeated patterns where there are 3 or more instances of a pattern.
- Asked for a survey of the codebase, with suggestions for architectural refinements.
- Asked for all six of the survey's main refinements to be carried out, by a group of subagents that the agent manages: the nested backend drawing only when asked, one interface for the overlays, draw order and hit-test order from one list, one owner for each window's geometry, the workspace model pulled out of `State`, and `titlebar.rs` split up with `State`'s fields grouped.
- Asked for the refinements to be committed and pushed.
- Asked for the refinements' branch to be merged into `main`.

### 2026-12-01

- Asked for a review of remaining major architectural improvements on `main` and for the ideas and recommended refactoring phases to be written up as follow-up files in `follow-ups/`: a shared async icon cache, unifying the per-frame rendering pipeline across backends, reorganizing the flat module layout and splitting `config.rs`, a central window store, first-class workspace kinds and decoupled window stacking, splitting `Core` and `Shell` layers, a live-reloadable shell architecture, and the phased sequencing plan.
- Asked for Phase 1 of the architectural refactoring plan to be carried out: the shared async icon cache, the unified per-frame rendering pipeline across backends, and reorganizing the flat `src/` modules into domain directories while splitting `config.rs`.

### 2026-12-07

- Asked that on the desktop workspace, maximizing a window have no margin on screens below a threshold set to the largest reasonable laptop display size (so it happens on laptops), while 4K/5K/6K external displays keep the margin and Super+Left/Right snapping keeps the margin everywhere.

### 2026-12-10

- Asked for drop shadows on windows in the desktop layout, with a more pronounced shadow on the foreground window.

### 2026-12-12

- Asked for a system fallback configuration: custco looks for a fallback config file in a standard location under `/etc`, and prefers one found in the user's directory.
- Asked for the system fallback configuration to be committed and pushed.
- Wanted to use Ghostty on the desktop workspace as well, which had needed an `exec -a` trick to keep the matching from finding the Ghostty process name. Decided that what's managed is determined by the config file: anything is a desktop window unless a window rule specifies it as managed. Agreed to the default `terminal` passing a class and a built-in rule matching it. This replaces keeping a different terminal, like kitty, for the desktop to tell the two apart.
- Asked for a slight animation on how windows appear when raised: the window starts a little smaller and above its actual position, and zooms into place as it fades in. Asked for it to be built and shown in a nested session.
- After trying it nested, asked for newly opened windows to zoom into place too, and for the animation to be exaggerated a tad more.

### 2026-12-13

- Asked for the zoom as windows appear to be committed and pushed.
- Asked for an MIT license and a public-facing README, with the outline up for review before drafting.
- Explained the motivation for custco and asked for a personal, reflective README with a little irreverence, highlighting unusual design decisions.

### 2026-12-14

- Reported that plugging an external Pro Display XDR into a fresh custco session started on the laptop blows a lot of windows up really huge. Asked that when sizing a window on a screen custco has never seen before in the session, it use the window's configured preferred size rather than blowing it up, along with a heuristic that never resizes an existing window to exceed the size ratio between the new screen and the previous one (for example, a screen twice the size never more than doubles an existing window).

### 2026-12-15

- Asked to focus and cycle through groups of windows with Super+letter, including Super+K for kagami and Super+C for work Chrome. Proposed tagging windows through window rules and mapping letters to groups separately, and asked for a review of the design and its edge cases.
- Asked to build the group shortcuts, have them respect shortcut inhibition and remove the old summon picker along with its code and tests.
- Confirmed that the letter bindings should be configurable and asked for the changes to be committed and pushed.
- Asked for a `volume-command` setting like `brightness-command`, then asked for the change to be committed and pushed.
- Asked for custco to request real-time scheduling for itself when the kernel supports it.
- Asked for a more direct way than RealtimeKit and said custco should have special privileges for it.
- Asked for the real-time scheduling changes to be committed and pushed.

### 2026-12-20

- Asked for Variable Refresh Rate (VRR / Adaptive-Sync) support on DRM outputs, with the Panther Lake laptop's `eDP-1` panel (VRR 30–120 Hz, PSR2, no Panel Replay) as the primary test hardware. Asked for a `vrr` config setting with `off` as the default, `on`, and `on-demand` for only while a fullscreen or `full-screen-view` window occupies an output, applied live on a config reload, because VRR on Intel eDP without Panel Replay can disable PSR2 and regress static idle power and the user wants to A/B test power and smoothness live. Per-output overrides only if they fit the KDL conventions cleanly, otherwise a top-level option to start with.
- As part of it, asked for the connector's VRR capability to be read and logged, for clear logging when VRR is enabled, disabled or rejected, for `Refresh::Variable` in presentation feedback while VRR is active, for the frame pacer to handle VRR's variable vblank timing, for unit tests and docs for the new option, and for notes on verifying VRR and its PSR2 interaction on the hardware.
- Asked for the VRR work to be committed and pushed.
- After the VRR work was pushed to a `vrr` branch instead, asked for it to be pushed to `main`, and for `CLAUDE.md` to say that all pushes go there unless specified otherwise.
- Asked why Slack showed UTC timestamps. Once it was traced to the session wrapper's capabilities making glibc drop `TZDIR` from custco's environment, which leaves Flatpak unable to tell the time zone on NixOS, asked for it to be fixed in custco.
- After a first fix in custco's startup code, said it would be easier to set the variable in the session wrapper, since that wrapper is NixOS-specific. The fix moved to `nix/module.nix`.
