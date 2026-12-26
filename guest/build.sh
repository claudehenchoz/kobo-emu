#!/bin/sh
# Build the driver, the guest binary and the initramfs. Needs kernel/build.sh first.
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
KSRC=${KSRC:-$ROOT/build/src/linux-6.12.123}
KOUT=$ROOT/build/kernel
OUT=$ROOT/build/guest
rm -rf "$OUT/mod"
mkdir -p "$OUT/mod" "$OUT/ramfs"
cp "$ROOT"/kernel/kobohw/* "$OUT/mod/"
make -s -C "$KSRC" O="$KOUT" ARCH=arm LLVM=1 LLVM_IAS=1 M="$OUT/mod" modules

# Stand-ins for vendor modules, by file name without .ko
STUBS="sdio_wifi_pwr sdio_bt_pwr mlan lowmem arcotg_udc wmt_drv wmt_cdev_bt wmt_cdev_bt_bluez configfs libcomposite usb_f_mass_storage"
STORAGE="g_file_storage g_mass_storage"
WIFI="8189fs 8192es dhd 8723ds 8821cs bcmdhd moal wlan_drv_gen4m"
rm -rf "$OUT/stubs" && mkdir -p "$OUT/stubs"
for m in $STUBS; do cp "$ROOT/kernel/stubs/stub.c" "$OUT/stubs/$m.c"; done
cp "$ROOT/kernel/stubs/wmt_wifi.c" "$OUT/stubs/wmt_chrdev_wifi.c"
for m in $STORAGE; do cp "$ROOT/kernel/stubs/storage.c" "$OUT/stubs/$m.c"; done
# The kernel's virtual access point, with our network name, loaded as the chip's driver.
for m in $WIFI; do
    # The interface name Kobo's rcS expects from each driver
    case $m in 8723ds|8821cs|bcmdhd|wlan_drv_gen4m) if=wlan0;; moal) if=mlan0;; *) if=eth0;; esac
    { echo "#define KOBO_IFNAME \"$if\"";     sed -e 's/"VirtWifi"/"Kobo Emulator"/; s/^#define VIRT_WIFI_SSID_LEN 8/#define VIRT_WIFI_SSID_LEN 13/; s/u8 ssid\[8\]/u8 ssid[VIRT_WIFI_SSID_LEN]/' \
        -e '/^module_init/d; /^module_exit/d; /__module_get(THIS_MODULE)/d; /module_put(THIS_MODULE)/d' \
        -e 's/^static int __init virt_wifi_init_module/static int virt_wifi_init_module/; s/^static void __exit virt_wifi_cleanup_module/static void virt_wifi_cleanup_module/' \
        "$KSRC/drivers/net/wireless/virtual/virt_wifi.c"
        cat "$ROOT/kernel/stubs/wifi_tail.c"; } > "$OUT/stubs/$m.c"
done
for m in $STUBS $STORAGE $WIFI wmt_chrdev_wifi; do echo "obj-m += $m.o"; done > "$OUT/stubs/Kbuild"
make -s -C "$KSRC" O="$KOUT" ARCH=arm LLVM=1 LLVM_IAS=1 M="$OUT/stubs" \
    KBUILD_EXTRA_SYMBOLS="$OUT/mod/Module.symvers" modules
[ -d "$OUT/uapi/include" ] ||
    make -s -C "$KSRC" O="$KOUT" ARCH=arm LLVM=1 INSTALL_HDR_PATH="$OUT/uapi" headers_install
clang --target=arm-linux-gnueabi -mcpu=cortex-a9 -mfloat-abi=soft -marm -Os -static -nostdlib \
    -ffreestanding -fno-stack-protector -fno-asynchronous-unwind-tables -fuse-ld=lld \
    -Wall -Wno-unused-parameter -isystem "$OUT/uapi/include" -I "$KSRC/tools/include/nolibc" \
    "$ROOT/guest/guest.c" -o "$OUT/kobo-guest"
cp "$OUT/kobo-guest" "$OUT/ramfs/init"
cp "$OUT/mod/kobohw.ko" "$OUT/ramfs/"
(cd "$OUT/ramfs" && printf 'init\nkobohw.ko\n' | cpio -o -H newc --quiet -R 0:0 | gzip -1) > "$OUT/initramfs.gz"
cp "$KOUT/arch/arm/boot/zImage" "$OUT/"
ls -l "$OUT/initramfs.gz" "$OUT/kobo-guest"
