# kobo-emu for agents and scripts

kobo-emu runs the real firmware of a Kobo e-reader on a PC, without a window if you
like. Use it to install your app, press and tap through it, look at the screen, read
logs and time its reactions. Every command returns when its work is done, exits with
0 only on success, and prints errors to stderr.

## Get it running

    curl -fsSL https://raw.githubusercontent.com/claudehenchoz/kobo-emu/main/install.sh | sh
    export PATH="$HOME/.local/bin:$PATH"
    kobo-emu doctor                 # names what is missing and how to install it
    kobo-emu start                  # first time: downloads firmware, 1-5 minutes
    kobo-emu screenshot home.png    # look at this picture

`doctor` usually asks for two packages, which need root:
`sudo apt install qemu-system-arm e2fsprogs`. Ask your user if you may not run that.
No KVM, display, GPU or root is needed otherwise.

`start` runs in the background and survives your shell. Always `kobo-emu poweroff`
at the end. The default model is the Libra H2O; give another with `-d`,
before the command: `kobo-emu -d clara-bw start`. `kobo-emu devices` lists them, with
screen sizes. Names ending in `-6` run firmware 6, the others 4.x.

Give each project its own devices, so that you never disturb someone else's:

    export KOBO_EMU_SET=myproject   # any word; keep it set for all commands

## The usual loop

    kobo-emu start
    kobo-emu install path/to/KoboRoot.tgz   # as a user would; restarts the device
    kobo-emu snapshot save ready            # the running device, 1 second
    # for every test:
    kobo-emu snapshot load ready            # 1 second, all changes undone
    kobo-emu push build/myapp /mnt/onboard/.adds/myapp/myapp
    kobo-emu tap 600 800
    kobo-emu wait --still
    kobo-emu screenshot after.png
    kobo-emu exec 'cat /mnt/onboard/.adds/myapp/log'

Next time, `kobo-emu start --snapshot ready` continues there in a few seconds.
`start --fresh` or `reset` goes back to a device that was just set up.

## Install and start an app

`install` takes one or more `KoboRoot.tgz` files and uses the firmware's updater. The
names `nickelmenu` and `nickeldbus` stand for these mods and are downloaded:

    kobo-emu install nickelmenu nickeldbus path/to/KoboRoot.tgz

An app that needs no installation is only pushed. File modes are kept, so `chmod +x`
it first. A NickelMenu entry starts it as on a real device:

    printf 'menu_item:main:My App:cmd_spawn:quiet:/mnt/onboard/.adds/myapp/start.sh\n' > entry
    kobo-emu push start.sh /mnt/onboard/.adds/myapp/
    kobo-emu push entry /mnt/onboard/.adds/nm/myapp
    kobo-emu tap 1137 1620          # Libra H2O: "NickelMenu" at the bottom right
    kobo-emu wait --still
    kobo-emu screenshot menu.png    # find your entry, then tap it

To start it without the menu, detach it, or `exec` waits for it to end:

    kobo-emu exec 'cd /mnt/onboard/.adds/myapp && setsid ./myapp > log 2>&1 < /dev/null &'

`exec` runs as root with few variables. Nickel also gives its children `PRODUCT`,
`PLATFORM`, `INTERFACE`, `WIFI_MODULE`, `NICKEL_HOME`, `DBUS_SESSION_BUS_ADDRESS` and
`LANG`; an app that reads those should be started from NickelMenu.

With NickelDBus, `kobo-emu exec 'qndb -a'` lists what you can ask Nickel to do.

Programs must be for 32-bit ARM Linux. Firmware 4.x has glibc 2.11, so
link statically or use a toolchain for Kobos such as NickelTC.

## Look and touch

- `screenshot FILE.png` has the panel's exact pixels, as `status --json` tells the
  size. Coordinates of `tap` and `swipe` are pixels of that picture, with 0 0 at the
  top left. The picture is portrait even if an app draws landscape.
- `tap X Y [--hold MS]`, `swipe X1 Y1 X2 Y2 [--duration MS]`,
  `key power|cover|home|light|prev|next`, `pen X1 Y1 X2 Y2 ...` (models with a pen).
- `wait --still` returns when nothing bigger than an icon has changed for 0.7 s. Use
  it before a screenshot, not `sleep`.
- Do not copy coordinates between models, or after installing NickelMenu, which adds
  a tab. Take a screenshot first.

## Measure

    kobo-emu measure -n 10 key next
    kobo-emu measure -n 5 --json tap 600 800
    kobo-emu measure exec 'killall -USR1 myapp'

For each run, in milliseconds since the action began: the end of the action itself
(`action_ms`), the first and the last screen update the app asked for, how many there
were, and how many of these were full refreshes, which flash. The reaction counts as
over after 700 ms of rest (`--quiet`). Repetitions happen one after another in the
same state, so `measure -n 10 key next` turns ten pages.

- **Times are those of the emulator, not of a device.** The processor is emulated, the
  refresh of e-ink takes no time, and other load on the PC counts. Compare two
  versions of your app on the same PC, from the same snapshot, with several runs. The
  number, size and kind of updates are the same as on a device.
- `start --trace` writes every update (time, position, waveform, mode) to the file
  that `start` names. It also logs access to unknown hardware.
- Memory and processor: `exec 'free; top -b -n 1 | head -20'`,
  `exec 'grep VmRSS /proc/$(pidof myapp)/status'`, `exec 'time ./myapp --bench'`.

## The rest of the hardware

| To test | |
|---|---|
| Network | `wifi on` joins the emulated network and keeps it on (restarts). The device then reaches the internet and, at 10.0.2.2, servers on this PC. `wifi off` is a device without a known network. After setup the network is known: some models join it by themselves, others after a tap on Nickel's Wi-Fi icon. |
| Sleep | `key power`, `wait --asleep`, then `key power` to wake it. Going to sleep takes about 25 s, as Nickel turns Wi-Fi off first. `key cover` closes the sleep cover. Any `exec`, `push` or `pull` wakes the kernel for as long as it runs. |
| USB | `usb computer`, tap Connect on the screen, `usb unplug`; or `usb charger` |
| Books | `push book.epub /mnt/onboard/`, then `usb computer`, Connect, `usb unplug`: Nickel looks for new books after that |
| System log | `logs`, or `logs -f` to follow |
| Files | `push FILE PATH`, `pull PATH FILE`. Nickel's database: `pull /mnt/onboard/.kobo/KoboReader.sqlite db`. Stop Nickel before you replace it. |
| Many models | they can run at the same time; count about one CPU core for each while it starts |

`kobo-emu help COMMAND` has all options.

## Differences to a real device

- Nickel and everything in user space is Kobo's. The kernel is a standard Linux 6.12
  with a driver that imitates the hardware, so vendor-specific ioctls beyond screen,
  touch, light, battery and sleep may be missing. `start --trace` shows them.
- There is no account, store or sync, and Kobo's servers are blocked. Nickel may say
  "Sync failed". That is normal here.
- The loopback interface is off, as the firmware leaves it. An app that talks to
  127.0.0.1 has to turn it on: `ifconfig lo 127.0.0.1`.
- No sound, no Bluetooth. New notebooks do not work.

## When something goes wrong

| | |
|---|---|
| `the emulator is not running` | `kobo-emu start`, with the same `-d` and `KOBO_EMU_SET` |
| It does not start | `kobo-emu status` names the folder with `run.log`, `console.log` (kernel) and `first-boot.log` |
| The device hangs | `kobo-emu poweroff --force`, then `start` |
| It is broken for good | `start --fresh`; if that fails too, `setup --force`. Both erase it. |
| The firmware cannot be downloaded | Allow `*.kobo.com` and `*.kobobooks.com`; the proxy in `HTTPS_PROXY` is used. Or `setup --firmware FILE`. |
| A tap does nothing | Look at a screenshot; the screen may be off or show a pop-up |

Do not publish what `kobo-emu` downloads or the device images made from it, such as in
CI caches or artifacts. They are Kobo's.

## In GitHub Actions

    - run: |
        sudo apt-get update && sudo apt-get install -y --no-install-recommends qemu-system-arm e2fsprogs
        curl -fsSL https://raw.githubusercontent.com/claudehenchoz/kobo-emu/main/install.sh | sh
        echo "$HOME/.local/bin" >> "$GITHUB_PATH"
    - run: |
        kobo-emu start
        kobo-emu install build/KoboRoot.tgz
        # your tests
        kobo-emu poweroff

`KOBO_EMU_VERSION=v0.1.0` in front of `sh` keeps one version.

## Work on kobo-emu itself

The README says how to build it. `host/` is the program, `kernel/` and `guest/` make
what runs inside. Devices of a source checkout are in `build/devices`, and people keep
their own there: set `KOBO_EMU_SET` before you try anything. `cargo test`,
`tests/smoke.sh` (one model, all features, 3 minutes) and `tests/devices.sh` (all
models) must pass.
