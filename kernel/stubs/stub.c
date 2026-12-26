// SPDX-License-Identifier: GPL-2.0
/*
 * Stands in for a vendor module that cannot load on our kernel. Kobo's scripts
 * insert it and check lsmod, but need nothing else from it.
 */
#include <linux/module.h>

MODULE_DESCRIPTION("Kobo emulator stand-in");
MODULE_LICENSE("GPL");
