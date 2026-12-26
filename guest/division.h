/* SPDX-License-Identifier: GPL-2.0 */
/*
 * Kobo's libgcc divides in software, because the oldest models have no divide
 * instruction. Qt does that for every pixel it blends, which takes 40 % of a
 * page turn here. The emulated processor can divide, so let these functions
 * use it. Their results stay the same, also for a division by zero.
 */
struct division {
	const char *name;
	unsigned int old[8];	/* how the function begins */
	unsigned int at, len;	/* what to replace, in words */
	unsigned int new[5];
};

static const struct division divisions[] = {
	{ "__udivsi3",
	  { 0xe2512001, 0x012fff1e, 0x3a000023, 0xe1500001, 0x9a00001a, 0xe1110002, 0x0a00001b, 0xe16f3f11 },
	  0, 4, {
		0xe3510000,	/* cmp r1, #0 */
		0x1730f110,	/* udivne r0, r0, r1 */
		0x112fff1e,	/* bxne lr */
		0xea000022,	/* b to the original's division by zero */
	  } },
	{ "__divsi3",	/* __aeabi_idivmod enters at the third word */
	  { 0xe3510000, 0x0a000030, 0xe020c001, 0x42611000, 0xe2512001, 0x0a00001f, 0xe1b03000, 0x42603000 },
	  2, 2, {
		0xe710f110,	/* sdiv r0, r0, r1 */
		0xe12fff1e,	/* bx lr */
	  } },
	{ "__umodsi3",
	  { 0xe2512001, 0x3a000025, 0x11500001, 0x03a00000, 0x81110002, 0x00000002, 0x912fff1e, 0xe16f2f11 },
	  0, 5, {
		0xe3510000,	/* cmp r1, #0 */
		0x1732f110,	/* udivne r2, r0, r1 */
		0x10600192,	/* mlsne r0, r2, r1, r0 */
		0x112fff1e,	/* bxne lr */
		0xea000022,	/* b to the original's division by zero */
	  } },
	{ "__modsi3",
	  { 0xe3510000, 0x0a00002b, 0x42611000, 0xe1b0c000, 0x42600000, 0xe2512001, 0x11500001, 0x03a00000 },
	  2, 3, {
		0xe712f110,	/* sdiv r2, r0, r1 */
		0xe0600192,	/* mls r0, r2, r1, r0 */
		0xe12fff1e,	/* bx lr */
	  } },
};
