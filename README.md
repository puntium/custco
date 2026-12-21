# custco

I wanted to see if modern LLMs could build me an entire desktop environment.
One of the ground rules was that I wasn't allowed to write any of the code.

So far I've held up my end of the bargain. I haven't written a single line.

custco is a Wayland compositor and desktop shell written in Rust with
[Smithay](https://smithay.github.io/). It gives me a familiar floating desktop
for apps like Chrome and Slack, plus managed workspaces where I can experiment
with how I want to work with a bunch of terminals and AI agents.

The name is short for **cust**om **co**mpositor. It sounded like Costco and
I thought that was funny.

![The custco desktop with Firefox showing this README, Vim editing the compositor’s Rust code, and btop monitoring the system](docs/images/custco-desktop.png)

*Wallpaper by [Andrei Castanha on Unsplash](https://unsplash.com/photos/qTZr2TEUNBo).*

## Why custco?

I was using macOS and, on Linux, GNOME. I still like macOS quite a bit, but
good luck changing how it manages your windows. GNOME gave me more pieces to
play with, though by the time I'd made a list of the things I wanted to
change, I was looking at patching a bunch of core components anyway.

Seeing projects like [Omarchy](https://omarchy.org/) got me wondering how far
I could take this. If I started from scratch and built exactly the desktop I
wanted, could I make it faster, more reliable, and easier to work on? And
could I do it without having to remember how to write Rust?

Getting an AI to build a working compositor went better than I expected.
Getting Spotify to share my enthusiasm for experimental window management
went considerably worse.

I tried some pretty wild ideas. It turns out Chrome, Slack, Spotify, and a
lot of other big apps have fairly specific expectations about how a desktop
works. Every time I made an exception for one of them, I got a little closer
to reinventing a conventional desktop. Eventually I gave them one.

That freed me up to be much more opinionated everywhere else. Increasingly,
what I do at a computer is talk to agents and check their work. Today I can
get pretty far with a few terminals. But if I'm switching between agents,
should the compositor know what an agent is? Should I be able to see what
each one is up to, even if all it gets on screen is a little avatar? The
managed workspaces are where I want to try out ideas like that.

There's another experiment here, too. **How configurable does software need
to be if you can ask an AI to change the source?** I'd like to find out how
far I can get by keeping the code small and easy to change. Every new setting
adds combinations of behaviour to reason about and test. On the other hand,
I really don’t want to restart my Wayland session to tweak one window rule.
So yes, there's a config file.

## How it works

Try this once you have custco running. Super is the Windows or Command key.

1. Press **Super+Enter** on the desktop. You get a floating terminal (kitty
   by default), alongside whatever else you've opened. There's a taskbar at
   the bottom.
2. Press **Super+Shift+Enter**. You get a new managed workspace, called a
   *layout*, with a Ghostty terminal in it. Start an agent here.
3. Press **Super+Enter** again. This time custco fits a second terminal into
   the layout. Use it to review the diff or run the tests.
4. Press **Super+1** to go back to the desktop. **Super+2** takes you back
   to the first layout, with both terminals in place.

Windows go to the desktop by default. The managed terminal command gives
its windows a special app ID (`custco.managed`). You can opt other windows
in with a rule.

## A few things I like

- **The taskbar and window switchers live in the compositor.** I want them
  to be fast and to agree with the window manager about which windows exist
  and which one has focus.
- **You can find a window visually.** Press Super+/ for a grid of thumbnails,
  then type to narrow it down.
- **You can move a window with two fingers.** Scroll over its title bar, or
  hold Super and scroll anywhere over the window.
- **Snapping remembers where you came from.** Super+Left puts a window on
  the left half. Super+Up takes it to the top-left quarter. Super+Down takes
  it back to the left half.

## Project status

This is my personal desktop and an ongoing experiment. The floating desktop
and managed layouts work today. The part about the compositor understanding
agents is an open question. Expect the managed side in particular to change.

## Getting started

### Run it inside your current desktop

You’ll need Git and Nix with flakes enabled. From a Linux Wayland session, run

```sh
git clone https://github.com/puntium/custco.git
cd custco
nix develop -c cargo run
```

custco opens in a window. The development shell supplies the Rust toolchain,
libraries, terminals, and launcher. Try the [walkthrough](#how-it-works)
above. Press **Ctrl+Alt+Backspace** inside custco to quit.

### Try a full session in a VM

```sh
nix develop -c custco-vm
```

This builds the checkout and boots a NixOS QEMU VM running custco as the
session compositor with a [sample Quickshell bar](nix/quickshell/shell.qml).
In the VM, Ctrl+Alt+Backspace restarts custco with the latest local build.

### Use it as a NixOS session

Add custco to your flake inputs with
`inputs.custco.url = "github:puntium/custco";`. Bind `custco` in your flake's
`outputs` arguments, then include these entries in your NixOS `modules` list.

```nix
custco.nixosModules.default
{ programs.custco.enable = true; }
```

Rebuild your system and select custco in your display manager. The
[NixOS module](nix/module.nix) also sets up portal support for screenshots
and screen sharing.

### Real-time scheduling

At startup, custco asks Linux for round-robin real-time scheduling
(`SCHED_RR`, priority 1) for the thread that handles input and draws frames.
The NixOS module gives the login session launcher `CAP_SYS_NICE` for this
request. custco drops the capability before reading your config or starting
other programs. Worker threads and apps keep normal scheduling.

Running `custco` nested makes the same request with your usual permissions.
If the kernel declines, custco logs the reason and keeps running.

glibc removes `TZDIR` from the environment of a program that starts with a
capability, and on NixOS Flatpak needs it to find the time zone. So the
module's launcher sets it back to NixOS's value before it starts custco.
Without it, Flatpak apps show times in UTC.

## Keyboard shortcuts

| Shortcut | Action |
| --- | --- |
| Super+Space | Open the launcher (fuzzel by default) |
| Super+Enter | Open a terminal in the current workspace |
| Super+Shift+Enter | Start a new managed layout with a terminal |
| Super+1 | Return to the desktop |
| Super+2 through Super+9, Super+0 | Jump to a managed layout by position |
| Super+Tab | Cycle through the desktop and layouts |
| Super+letter | Focus or cycle through a configured window group |
| Super+/ | Search all windows |
| Alt+Tab | Switch windows |
| Super+Arrow keys | Snap, maximize, or restore a window |
| Ctrl+Alt+Backspace | Quit custco (asks for confirmation in a full session) |

## Configuration

custco reads `~/.config/custco/config.kdl` (or
`$XDG_CONFIG_HOME/custco/config.kdl` if set). If there's no user file, it
looks for `/etc/custco/config.kdl`. The two files aren't merged.

For example, to use Ghostty on the floating desktop too and keep
picture-in-picture windows on top, save this as your config.

```kdl
desktop-terminal "ghostty" "--gtk-single-instance=false"

window-rules {
    window title="^Picture in picture$" {
        always-on-top
    }
}
```

custco reloads the file when you save it. If parsing or validation fails,
the previous configuration stays active. See the [config schema](src/config/schema.rs)
for the available settings.

### Volume keys

By default, custco runs `wpctl` for volume and mute. To use your own script,
give its name or full path followed by its arguments, just as you would
with `brightness-command`.

```kdl
volume-command "my-volume" "{change}"
```

For volume up and down, custco replaces `{change}` with `+10` or `-10`
(in percent). The mute keys pass `mute` for the audio output and `mic-mute`
for the microphone.

### Variable refresh rate

On screens that support it, custco can use variable refresh rate (VRR, also
called adaptive sync), so a frame shows as soon as it's ready instead of
waiting for the next fixed refresh. It's off by default.

```kdl
vrr "on-demand"
```

| Setting | What it does |
| --- | --- |
| `"off"` | Every screen refreshes at a fixed rate. This is the default. |
| `"on"` | Every VRR-capable screen uses VRR all the time. |
| `"on-demand"` | A VRR-capable screen uses VRR only while a fullscreen window or a full screen view is on it. |

The setting takes effect as soon as you save the file, and only when custco
is the root compositor. Nested, the host compositor decides.

On some laptop panels, VRR stops the panel from refreshing itself (PSR)
while the picture is still, which costs battery. `"on-demand"` keeps the
ordinary desktop at a fixed rate for that reason. A screen that has to
blank for a moment to switch VRR, as HDMI ones do, only gets it with
`"on"`.

custco's log says whether each screen supports VRR when it turns on, and
has a line each time VRR is turned on or off for a screen or the kernel
refuses it. `custco --watch-frames` shows `"vrr":true` on the draws for a
screen that has it on.

### Window groups

Give windows a group in `window-rules` and bind a letter to that group in
`group-shortcuts`. For example, if your personal Chrome uses a different
app ID, this keeps it out of Super+C. Run `custco --list-windows` to see
the app IDs in your session.

```kdl
window-rules {
    window title=".*" app-id="^google-chrome$" {
        group "work-chrome"
    }
    window title=".*" app-id="^kagami$" {
        group "kagami"
    }
}

group-shortcuts {
    c "work-chrome"
    k "kagami"
}
```

Press Super+C to go straight to your last used work Chrome window, even
if it's minimized or on another workspace. If a work Chrome window already
has focus and there's another one, the switcher opens with the next one
selected. Hold Super and tap C again to keep cycling. Shift reverses
direction. Release Super to commit or press Escape to cancel. With no
matching windows, the shortcut does nothing.

Each letter A–Z can be bound once, regardless of case. Group names are
case-sensitive. Repeat `group` to put a window in several groups. All
matching rules contribute, and each window appears once in a group, with
its dialogs counted together. The list stays in the same order until you
finish switching, even if the rules change. A client that inhibits keyboard
shortcuts keeps Super+letter for itself.

## Hacking on custco

If your idea of a good desktop is fundamentally different from mine, please
fork this and see what you and your AI can come up with. I'd love to see more
working examples of different approaches to window management that we can
all borrow from. Patches that fit what I'm doing here are welcome too.

Start in [src/wm](src/wm) for window management, [src/ui](src/ui) for the
built-in shell, and [src/input.rs](src/input.rs) for shortcuts. Run the tests
with `nix develop -c cargo test` and try changes in a nested session.

## License

[MIT](LICENSE)
