/* SPDX-License-Identifier: GPL-2.0 */
#ifndef KOBOHW_SUNXI_H
#define KOBOHW_SUNXI_H

#include <linux/types.h>

struct sunxi_update {
	u32 left, top, width, height;
	u32 waveform, flags, marker, bpp, rotate, line_length, width_total, height_total;
	u32 offset;	/* of the buffer from the start of the framebuffer memory */
	bool full;
};

/* sunxi.c; the pool is `size` bytes at `offset` in the framebuffer memory */
int sunxi_setup(phys_addr_t fb_phys, size_t offset, size_t size, int boot_rotate);

/* kobohw.c */
extern bool sunxi_trace;
extern int sunxi_width, sunxi_height;
int sunxi_send_update(const struct sunxi_update *u);
void sunxi_wait_marker(u32 marker);

#endif
