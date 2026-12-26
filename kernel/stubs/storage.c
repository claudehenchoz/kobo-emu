// SPDX-License-Identifier: GPL-2.0
/*
 * Stands in for the USB mass storage gadget. While it is loaded the guest has
 * unmounted its user storage and the host may access it.
 */
#include <linux/init.h>
#include <linux/module.h>

void kobohw_export_storage(bool on);

static int __init storage_init(void)
{
	kobohw_export_storage(true);
	return 0;
}
static void __exit storage_exit(void)
{
	kobohw_export_storage(false);
}
module_init(storage_init);
module_exit(storage_exit);
MODULE_DESCRIPTION("Kobo emulator USB storage stand-in");
MODULE_LICENSE("GPL");
