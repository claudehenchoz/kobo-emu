/* SPDX-License-Identifier: GPL-2.0 */
/*
 * Memory shared between the guest driver and the host (an ivshmem BAR).
 * All fields are little-endian u32. Keep in step with host/src/shm.rs.
 */
#ifndef KOBOHW_SHM_H
#define KOBOHW_SHM_H

#define KOBOHW_MAGIC      0x4f424f4b /* "KOBO" */
#define KOBOHW_VERSION    1

#define KOBOHW_OFF_HDR    0x0000
#define KOBOHW_OFF_UPD    0x1000
#define KOBOHW_OFF_INP    0x8000
#define KOBOHW_OFF_FB     0x100000

#define KOBOHW_UPD_SLOTS  256
#define KOBOHW_INP_SLOTS  1024

struct kobohw_hdr {
	__u32 magic;		/* written last by the guest */
	__u32 version;
	/* framebuffer state, written by the guest */
	__u32 xres, yres, line_length, bpp, rotate, grayscale, yoffset;
	/* update ring: guest produces, host consumes */
	__u32 upd_head, upd_tail;
	/* input ring: host produces, guest consumes */
	__u32 inp_head, inp_tail;
	/* guest -> host state */
	__u32 fl_white, fl_color, led, power_state;
	/* host -> guest state */
	__u32 host_alive;	/* host bumps it; unchanged means no host */
	__u32 bat_capacity, bat_status, usb_plugged;
	__u32 unused;
	__u32 suspended;	/* guest -> host: 1 on the way or a nap of Nickel, 2 asleep */
	__u32 stay_awake;	/* host -> guest: a command is running */
	__u32 usb_exported;	/* guest -> host: user storage is the host's */
	__u32 splash;		/* guest sets, host clears: Nickel has not drawn its first page yet */
};

struct kobohw_upd {
	__u32 top, left, width, height;
	__u32 waveform, mode, marker, flags;
	__u32 bpp, rotate, line_length, xres, yres, yoffset, grayscale, dither;
};

/* dev: 0 = keys, 1 = touch */
struct kobohw_inp {
	__u32 dev, type, code, value;
};

/* Added to the update flags, whose low bits are Freescale's */
#define KOBOHW_FLAG_NO_CFA	0x80000000u
/* `dither` holds the offset of the picture in the framebuffer memory */
#define KOBOHW_FLAG_OFFSET	0x40000000u
#define KOBOHW_FLAG_NICKEL	0x20000000u	/* drawn by Nickel */

#endif
