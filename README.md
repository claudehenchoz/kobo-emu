# kobo-emu

Runs the real Kobo firmware (Nickel and all) in QEMU, for developing Kobo
software without the device. `kobo-emu devices` lists the 24 models, from the
first Kobo Touch to the Libra Colour. The four newest can also run firmware 6,
as a second machine: `libra-colour-6`, `clara-bw-6`, `clara-colour-6`,
`elipsa-2e-6`.

**Agents: read [AGENTS.md](AGENTS.md).** For your own project, tell yours something
like: *"Test the app with https://github.com/claudehenchoz/kobo-emu, see its
AGENTS.md."*

## Install

    sudo apt install qemu-system-arm e2fsprogs      # Debian, Ubuntu
    curl -fsSL https://raw.githubusercontent.com/claudehenchoz/kobo-emu/main/install.sh | sh
    kobo-emu doctor                                 # is everything there?

The script puts the [latest release](https://github.com/claudehenchoz/kobo-emu/releases)
in `~/.local/lib/kobo-emu` and a link in `~/.local/bin`, and needs no root. You can also
unpack the archive anywhere and run `kobo-emu` in it. To update, run it again.

| Your computer needs | |
|---|---|
| Linux on x86-64 | with glibc 2.35 or newer: Ubuntu 22.04, Debian 12, Fedora 36 or later, Arch |
| QEMU 6.2 or newer | `qemu-system-arm`; on Arch and Fedora that is also the package name |
| e2fsprogs | `mke2fs` and `debugfs` |
| curl, tar | only for the install script |
| 2 GB of disk for each model | in `~/.local/share/kobo-emu`, or `KOBO_EMU_HOME` |
| 1 GB of free memory | for each running model |
| internet | when a model is first set up: 100 to 350 MB from Kobo's servers |
| X11 or Wayland | only for the window |

It needs no KVM, and works in containers and CI.

## Use

    kobo-emu start --window         # first time: download firmware, build storage
    kobo-emu poweroff

`start` returns when the device is ready; without `--window` it runs unseen.
These use the Libra H2O. For another model, name it: `kobo-emu start sage`, and
`kobo-emu -d sage tap 100 200` for all other commands.

In the window the mouse is your finger. On the Elipsas, Sage and Libra Colour
the right button is the pen and the middle button its eraser.
Right/PageDown/Space and Left/PageUp are the page buttons, `p` is
power, `c` the sleep cover. Closing the window shuts the device down.

From another terminal, while it runs:

| Command | |
|---|---|
| `install a/KoboRoot.tgz b/KoboRoot.tgz` | install mods with the firmware's updater; `install nickelmenu` and `nickeldbus` download these |
| `push FILE PATH`, `pull PATH FILE` | copy files |
| `exec 'CMD'`, `shell`, `logs -f` | run commands, read the system log |
| `tap X Y [--hold MS]`, `swipe X1 Y1 X2 Y2`, `key next` | input, in panel pixels |
| `pen X1 Y1 X2 Y2 ... [--tool erase\|highlight]` | draw with the Kobo Stylus |
| `screenshot out.png` | what the panel shows, without ghosts |
| `wait --still` | wait until the screen has stopped changing |
| `measure -n 10 key next` | time the screen's reaction |
| `wifi on`, `wifi off` | join the emulated network, or forget it |
| `key power`, then `wait --asleep` | put it to sleep and wait until the kernel is suspended; any command wakes it |
| `usb computer`, `usb charger`, `usb unplug` | plug events; tap Connect on the screen |
| `snapshot save\|load\|delete NAME`, `snapshot list` | whole running device, about 1 s |
| `reset` | back to the state after `setup` |
| `reboot`, `poweroff`, `status` | |

`start --snapshot NAME` starts from a snapshot instead of booting, `start --fresh` from
the state after setup. `run` is like `start`, but stays in the foreground. `setup`
only prepares a model. Devices are separate for each value of `KOBO_EMU_SET`.

Books copied with `push` appear after a USB session or a library rescan, like
on the device. For Wi-Fi, use `wifi on`, or tap its
icon and choose "Kobo Emulator".

## What is real and what is not

- Everything in user space is Kobo's. The kernel is a stock Linux 6.12 with
  `kernel/kobohw`, which imitates the screen, touch, buttons, lights, battery
  and sleep. Vendor kernel modules are replaced by stand-ins of the same name.
- An update package lacks parts every device already has (D-Bus settings,
  library links, udev). `host/src/image.rs` recreates them.
- `setup` adds a local account so Nickel skips the sign-in. Kobo's servers are
  blocked in `/etc/hosts`: no updates, store or sync.
- The Libra H2O is the reference. The other models are only tested to start,
  stand upright, react to taps, sleep, wake and shut down (`tests/devices.sh`).
- Firmware 6 takes a minute or two to start; a snapshot avoids the wait. Its
  screen reader is given a silent voice, because loading the real ones doubles
  that time and there is no sound. The count of failed starts is cleared at
  each start, and the second processor core stays on.
- Kobo's libgcc divides in software. On firmware 4.x the emulator changes four
  functions in `/lib/libgcc_s.so.1` to use the processor's divide instruction
  (`guest/division.h`). Results are the same, and drawing is much faster.
- The window flashes the parts that get a full refresh, and other refreshes
  leave a faint ghost of the old picture. How strong is a guess.
- The pen writes in PDFs and KEPUBs. New notebooks do not work: Kobo delivers
  their handwriting files only by sync.
- Speed differs from the device. `measure` can compare two versions of an app, but
  does not tell how fast they are on a Kobo.
- The devices and downloads are Kobo's files. Do not publish them.

## Build

Needs clang, lld, llvm, make, flex, bison, bc, cpio, rsync, curl, the headers of OpenSSL, and
Rust, besides the packages above. The first command downloads Linux (150 MB).

    kernel/build.sh && guest/build.sh && cargo build --manifest-path host/Cargo.toml
    alias kobo-emu=$PWD/host/target/debug/kobo-emu

A checkout keeps its devices in `build/devices`, apart from those of an installed
release. `tests/smoke.sh` tries most features, `tests/devices.sh` all models, and
`package.sh` packs a release. GitHub builds and tests each push; a tag such as
`v0.1.0`, equal to the version in `host/Cargo.toml`, publishes a release.

Optional, for page turns that are about a third faster: `qemu/build.sh` downloads
QEMU 11.2.0 and builds it for your processor, with a small patch. It needs ninja and
the headers of glib and libslirp, and takes a few minutes. A checkout uses the result
in `build/qemu` if it is there; an installed release does with
`KOBO_EMU_QEMU=.../build/qemu/qemu-system-arm`.

## License

GPL-2.0, see `LICENSE`. Not affiliated with Rakuten Kobo. This repository
contains none of Kobo's software: `setup` downloads the firmware from Kobo's
servers to your computer, and it remains subject to Kobo's terms.
