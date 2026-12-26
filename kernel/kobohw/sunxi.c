// SPDX-License-Identifier: GPL-2.0
/*
 * AllWinner's display interface: buffers come from /dev/ion and are shown with
 * ioctls on /dev/disp. Buffers live in the memory shared with the host, after
 * the framebuffer. Structures as in FBInk's sunxi-kobo.h and ion-kobo.h.
 */
#include <linux/anon_inodes.h>
#include <linux/cdev.h>
#include <linux/device.h>
#include <linux/file.h>
#include <linux/fs.h>
#include <linux/miscdevice.h>
#include <linux/mm.h>
#include <linux/module.h>
#include <linux/slab.h>
#include <linux/uaccess.h>
#include "sunxi.h"

/* ---- buffers ------------------------------------------------------------- */

struct ion_alloc { u32 len, align, heap_mask, flags; s32 handle; };
struct ion_fd { s32 handle, fd; };

struct buffer {
	size_t offset, size;	/* in the pool */
	int refs;		/* one for the handle, one for each fd */
	struct file *owner;	/* whose handle it is, NULL once freed */
};
static struct buffer buffers[32];
static DEFINE_MUTEX(buffers_lock);
static phys_addr_t pool_phys;
static size_t pool_offset, pool_size;	/* offset in the framebuffer memory */

static int buffer_alloc(size_t size, struct file *owner)
{
	size_t at = 0;
	int i, slot = -1;

	size = PAGE_ALIGN(size);
	if (!size || size > pool_size)
		return -ENOMEM;
again:
	for (i = 0; i < ARRAY_SIZE(buffers); i++) {
		struct buffer *b = &buffers[i];

		if (!b->refs)
			slot = i;
		else if (at < b->offset + b->size && b->offset < at + size) {
			at = b->offset + b->size;
			goto again;
		}
	}
	if (slot < 0 || at + size > pool_size) {
		pr_warn("kobohw: no memory for a %zu byte buffer\n", size);
		return -ENOMEM;
	}
	buffers[slot] = (struct buffer){ at, size, 1, owner };
	return slot;
}

static int buffer_mmap(struct file *f, struct vm_area_struct *vma)
{
	struct buffer *b = f->private_data;

	vma->vm_page_prot = pgprot_writecombine(vma->vm_page_prot);
	return vm_iomap_memory(vma, pool_phys + b->offset, b->size);
}
static int buffer_release(struct inode *i, struct file *f)
{
	struct buffer *b = f->private_data;

	mutex_lock(&buffers_lock);
	b->refs--;
	mutex_unlock(&buffers_lock);
	return 0;
}
static const struct file_operations buffer_fops = {
	.owner = THIS_MODULE, .mmap = buffer_mmap, .release = buffer_release,
};

static struct buffer *owned(int handle, struct file *f)
{
	if (handle < 1 || handle > ARRAY_SIZE(buffers) || buffers[handle - 1].owner != f)
		return NULL;
	return &buffers[handle - 1];
}

static long ion_ioctl(struct file *f, unsigned int cmd, unsigned long arg)
{
	void __user *p = (void __user *)arg;
	struct ion_alloc a;
	struct ion_fd d;
	struct buffer *b;
	int ret = 0;

	if (_IOC_TYPE(cmd) != 'I')
		return -ENOTTY;
	mutex_lock(&buffers_lock);
	switch (_IOC_NR(cmd)) {
	case 0: /* ALLOC */
		ret = -EFAULT;
		if (copy_from_user(&a, p, sizeof(a)))
			break;
		ret = buffer_alloc(a.len, f);
		if (ret < 0)
			break;
		a.handle = ret + 1;
		ret = copy_to_user(p, &a, sizeof(a)) ? -EFAULT : 0;
		break;
	case 1: /* FREE */
		ret = -EFAULT;
		if (get_user(d.handle, (s32 __user *)p))
			break;
		ret = -EINVAL;
		b = owned(d.handle, f);
		if (!b)
			break;
		b->owner = NULL;
		b->refs--;
		ret = 0;
		break;
	case 2: /* MAP */
	case 4: /* SHARE */
		ret = -EFAULT;
		if (copy_from_user(&d, p, sizeof(d)))
			break;
		ret = -EINVAL;
		b = owned(d.handle, f);
		if (!b)
			break;
		ret = anon_inode_getfd("[ion]", &buffer_fops, b, O_RDWR | O_CLOEXEC);
		if (ret < 0)
			break;
		b->refs++;
		d.fd = ret;
		ret = copy_to_user(p, &d, sizeof(d)) ? -EFAULT : 0;
		break;
	case 6: /* CUSTOM: cache flushes */
	case 7: /* SYNC */
		break;
	default:
		pr_info("kobohw: ion ioctl %08x from %s not handled\n", cmd, current->comm);
		ret = -EINVAL;
	}
	mutex_unlock(&buffers_lock);
	return ret;
}
static int ion_release(struct inode *inode, struct file *f)
{
	int i;

	mutex_lock(&buffers_lock);
	for (i = 0; i < ARRAY_SIZE(buffers); i++)
		if (buffers[i].refs && buffers[i].owner == f) {
			buffers[i].owner = NULL;
			buffers[i].refs--;
		}
	mutex_unlock(&buffers_lock);
	return 0;
}
static const struct file_operations ion_fops = {
	.owner = THIS_MODULE, .open = nonseekable_open, .release = ion_release, .unlocked_ioctl = ion_ioctl,
};
static struct miscdevice ion_misc = { .minor = MISC_DYNAMIC_MINOR, .name = "ion", .fops = &ion_fops };

/* ---- display ------------------------------------------------------------- */

struct disp_area { u32 left, top, right, bottom; };
struct disp_size { u32 width, height; };
struct disp_fb2 {
	s32 fd, y8_fd;
	struct disp_size size[3];
	u32 align[3];
	u32 format, color_space;
	s32 right_fd;
	bool pre_multiply;
	s64 crop[4];
	u32 flags, scan, eotf;
	s32 depth;
	u32 fbd_en;
	s32 metadata_fd;
	u32 metadata_size, metadata_flag;
};
/* disp_layer_config2 */
struct disp_layer2 {
	u32 mode;
	u8 zorder, alpha_mode, alpha_value;
	struct { s32 x, y; u32 width, height; } window;
	bool stereo;
	u32 stereo_mode;
	struct disp_fb2 fb;
	u32 id;
	struct { bool used; u32 mode, rows, cols; s32 fd; } atw;
	bool enable;
	u32 channel, layer_id;
};

static int boot_rotate;
static u32 frame;

static int show(struct disp_layer2 *l, const struct disp_area *a, u32 mode, u32 degrees)
{
	struct sunxi_update u = {};
	u32 bytes, stride, pitch_align = l->fb.align[0];
	struct buffer *b;
	struct file *f;
	int ret = -EINVAL;

	f = fget(l->fb.y8_fd > 0 ? l->fb.y8_fd : l->fb.fd);
	if (!f)
		return -EBADF;
	if (f->f_op != &buffer_fops)
		goto out;
	b = f->private_data;
	bytes = l->fb.format == 0x50 ? 1 : l->fb.format < 8 ? 4 : l->fb.format == 0x0a ? 2 : 0;
	if (!bytes || !l->fb.size[0].width) {
		pr_info("kobohw: disp format %x not handled\n", l->fb.format);
		goto out;
	}
	stride = l->fb.size[0].width * bytes;
	if (pitch_align)
		stride = ALIGN(stride, pitch_align);
	if (a->right < a->left || a->bottom < a->top || a->right >= l->fb.size[0].width ||
	    a->bottom >= l->fb.size[0].height || (u64)stride * l->fb.size[0].height > b->size) {
		pr_info("kobohw: disp area %u,%u-%u,%u of %ux%u\n", a->left, a->top, a->right,
			a->bottom, l->fb.size[0].width, l->fb.size[0].height);
		goto out;
	}
	u.left = a->left;
	u.top = a->top;
	u.width = a->right - a->left + 1;
	u.height = a->bottom - a->top + 1;
	/* Waveforms and flags as Freescale numbers them */
	u.waveform = (mode & 0xff) == 0x02 ? 1 : (mode & 0xff) == 0x10 ? 4 : 2;
	u.flags = (mode & 0x10000 ? 1 : 0) | (mode & 0x400000 ? 2 : 0);
	u.full = !(mode & 0x400);
	u.bpp = bytes * 8;
	u.line_length = stride;
	u.width_total = l->fb.size[0].width;
	u.height_total = l->fb.size[0].height;
	u.offset = pool_offset + b->offset;
	u.rotate = (boot_rotate - degrees / 90) & 3;
	u.marker = ++frame ?: ++frame;
	ret = sunxi_send_update(&u) ?: u.marker;
out:
	fput(f);
	return ret;
}

static long disp_ioctl(struct file *f, unsigned int cmd, unsigned long arg)
{
	u32 v[7], degrees;
	struct disp_layer2 *l;
	struct disp_area a;
	int ret;

	switch (cmd) {
	case 0x0406: /* EINK_UPDATE2 */
		if (copy_from_user(v, (void __user *)arg, sizeof(v)) ||
		    copy_from_user(&a, (void __user *)(uintptr_t)v[0], sizeof(a)) ||
		    get_user(degrees, (u32 __user *)(uintptr_t)v[5]))
			return -EFAULT;
		l = memdup_user((void __user *)(uintptr_t)v[3], sizeof(*l));
		if (IS_ERR(l))
			return PTR_ERR(l);
		ret = show(l, &a, v[2], degrees);
		if (sunxi_trace)
			pr_info("kobohw: disp update %u,%u-%u,%u layers %u id %u mode %x rotate %u format %x size %ux%u align %u fd %d/%d = %d (%s)\n",
				a.left, a.top, a.right, a.bottom, v[1], l->layer_id, v[2], degrees, l->fb.format,
				l->fb.size[0].width, l->fb.size[0].height, l->fb.align[0],
				l->fb.fd, l->fb.y8_fd, ret, current->comm);
		kfree(l);
		if (ret < 0)
			return ret;
		return v[4] && put_user((u32)ret, (u32 __user *)(uintptr_t)v[4]) ? -EFAULT : 0;
	case 0x4014: /* EINK_WAIT_FRAME_SYNC_COMPLETE */
		if (get_user(v[0], (u32 __user *)arg))
			return -EFAULT;
		sunxi_wait_marker(v[0]);
		return 0;
	case 0x0404: /* EINK_GET_TEMP */
		return 25;
	case 0x0007:
		return sunxi_width;
	case 0x0008:
		return sunxi_height;
	case 0x0403: case 0x0405: case 0x0407:
	case 0x4010: case 0x4011: case 0x4012: case 0x4013:
	case 0x4015: case 0x4016: case 0x4099:
		return 0;
	}
	pr_info("kobohw: disp ioctl %x from %s not handled\n", cmd, current->comm);
	return -EINVAL;
}
static const struct file_operations disp_fops = {
	.owner = THIS_MODULE, .open = nonseekable_open, .unlocked_ioctl = disp_ioctl,
};

static ssize_t name_show(struct device *d, struct device_attribute *a, char *buf)
{
	return sysfs_emit(buf, "kobo-emu\n");
}
static DEVICE_ATTR_RO(name);
static DEVICE_INT_ATTR(minimum_pixels_for_dma, 0644, *(int[]){ 0 });
static struct attribute *waveform_attrs[] = {
	&dev_attr_name.attr, &dev_attr_minimum_pixels_for_dma.attr.attr, NULL
};
static const struct attribute_group waveform_group = { .name = "waveform", .attrs = waveform_attrs };
static const struct attribute_group *disp_groups[] = { &waveform_group, NULL };
static const struct class disp_class = { .name = "disp" };

int sunxi_setup(phys_addr_t fb_phys, size_t offset, size_t size, int boot)
{
	int major, ret;
	struct device *d;

	pool_phys = fb_phys + offset;
	pool_offset = offset;
	pool_size = size;
	boot_rotate = boot;
	major = register_chrdev(0, "disp", &disp_fops);
	if (major < 0)
		return major;
	ret = class_register(&disp_class);
	if (ret)
		return ret;
	d = device_create_with_groups(&disp_class, NULL, MKDEV(major, 0), NULL, disp_groups, "disp");
	return PTR_ERR_OR_ZERO(d) ?: misc_register(&ion_misc);
}
