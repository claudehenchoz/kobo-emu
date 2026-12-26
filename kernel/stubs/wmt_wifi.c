// SPDX-License-Identifier: GPL-2.0
/* Stands in for MediaTek's Wi-Fi power switch; Nickel writes 1 or 0 to it. */
#include <linux/fs.h>
#include <linux/miscdevice.h>
#include <linux/module.h>

static ssize_t wmt_write(struct file *f, const char __user *buf, size_t n, loff_t *pos)
{
	return n;
}
static const struct file_operations wmt_fops = { .owner = THIS_MODULE, .write = wmt_write };
static struct miscdevice wmt = { .minor = MISC_DYNAMIC_MINOR, .name = "wmtWifi", .fops = &wmt_fops };
module_misc_device(wmt);

MODULE_DESCRIPTION("Kobo emulator stand-in");
MODULE_LICENSE("GPL");
