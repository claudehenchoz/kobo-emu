# kobo-emu

Runs the real Kobo firmware (Nickel and all) in QEMU, for developing Kobo
software without the device. `kobo-emu devices` lists the 24 models, from the
first Kobo Touch to the Libra Colour. The four newest can also run firmware 6,
as a second machine: `libra-colour-6`, `clara-bw-6`, `clara-colour-6`,
`elipsa-2e-6`.

## Build

Needs `qemu-system-arm`, clang, lld, Rust, e2fsprogs, zstd, cpio, and the
Linux 6.12.123 source unpacked in `build/src/linux-6.12.123`.

    kernel/build.sh && guest/build.sh && cargo build --manifest-path host/Cargo.toml
    alias kobo-emu=$PWD/host/target/debug/kobo-emu

Optional, for faster page turns: `qemu/build.sh` downloads QEMU 11.2.0 and builds
it for your processor, with a small patch. It needs ninja and the headers of glib
and libslirp, and takes a few minutes. `kobo-emu` uses the result in `build/qemu`
if it is there. Run it again if an update of your system breaks it.

## Use

    kobo-emu setup                  # download firmware, build storage, first boot
    kobo-emu run                    # window; add --headless for scripts and CI
    kobo-emu wait                   # until Nickel shows its first page

These use the Libra H2O. For another model, name it: `kobo-emu setup sage`,
`kobo-emu run sage`, and `kobo-emu -d sage tap 100 200` for all other commands.

In the window the mouse is your finger. On the Elipsas, Sage and Libra Colour
the right button is the pen and the middle button its eraser.
Right/PageDown/Space and Left/PageUp are the page buttons, `p` is
power, `c` the sleep cover. Closing the window shuts the device down.

From another terminal, while it runs:

| Command | |
|---|---|
| `install a/KoboRoot.tgz b/KoboRoot.tgz` | install mods with the firmware's updater |
| `push FILE PATH`, `pull PATH FILE` | copy files |
| `exec 'CMD'`, `shell`, `logs -f` | run commands, read the system log |
| `tap X Y [--hold MS]`, `swipe X1 Y1 X2 Y2`, `key next` | input, in panel pixels |
| `pen X1 Y1 X2 Y2 ... [--tool erase\|highlight]` | draw with the Kobo Stylus |
| `screenshot out.png` | what the panel shows, without ghosts |
| `key power`, then `wait --asleep` | put it to sleep and wait until the kernel is suspended; any command wakes it |
| `usb computer`, `usb charger`, `usb unplug` | plug events; tap Connect on the screen |
| `snapshot save\|load\|delete NAME`, `snapshot list` | whole running device, about 1 s |
| `reset` | back to the state after `setup` |
| `reboot`, `poweroff` | |

`run --snapshot NAME` starts from a snapshot instead of booting.

Books copied with `push` appear after a USB session or a library rescan, like
on the device. For Wi-Fi, turn it on in Nickel and choose "Kobo Emulator".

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
- Speed differs from the device. Do not measure performance here.
- `build/` holds Kobo's files. Do not publish it.

## License

GPL-2.0, see `LICENSE`. Not affiliated with Rakuten Kobo. This repository
contains none of Kobo's software: `setup` downloads the firmware from Kobo's
servers to your computer, and it remains subject to Kobo's terms.
