/* SPDX-License-Identifier: MIT */
/*
 * The conf, the calibration file and the parameter list, the last against
 * the bytes that set OnePlus 15's Re25 on its TFA DSP module.
 */
#include "../tfadsp.h"

#include <assert.h>
#include <stdio.h>
#include <string.h>

static FILE *text(const char *s)
{
	return fmemopen((void *)s, strlen(s), "r");
}

static void test_conf(void)
{
	struct tfadsp_conf c;
	FILE *f;

	f = text("# a comment\n"
		 "card = OnePlus15\n"
		 "control = TFA DSP RX Params\n"
		 "instance = 0x40cc\n"
		 "calibration = oplus\n"
		 "calibration_file = /run/persist/media/tfa_cali.bin\n"
		 "channels = 2\n"
		 "min_mohm = 4000\n"
		 "max_mohm = 10000\n");
	assert(tfadsp_conf_parse(&c, f) == 0);
	fclose(f);
	assert(!strcmp(c.card, "OnePlus15"));
	assert(!strcmp(c.control, "TFA DSP RX Params"));
	assert(c.instance == 0x40cc && c.channels == 2);
	assert(c.min_mohm == 4000 && c.max_mohm == 10000);
	assert(!strcmp(c.calibration_file, "/run/persist/media/tfa_cali.bin"));

	/* a key it does not know, by line */
	f = text("card = OnePlus15\nvolume = 3\n");
	assert(tfadsp_conf_parse(&c, f) == 2);
	fclose(f);
	/* a relative calibration file */
	f = text("calibration_file = media/tfa_cali.bin\n");
	assert(tfadsp_conf_parse(&c, f) == 1);
	fclose(f);
	/* more channels than the module takes */
	f = text("channels = 5\n");
	assert(tfadsp_conf_parse(&c, f) == 1);
	fclose(f);
	/* a key missing */
	f = text("card = OnePlus15\ncontrol = TFA DSP RX Params\n");
	assert(tfadsp_conf_parse(&c, f) == -1);
	fclose(f);
}

static void test_calibration(void)
{
	unsigned int mohm[2];

	assert(tfadsp_calibration_parse("oplus", "      5917      6116", 20, 2, mohm) == 0);
	assert(mohm[0] == 5917 && mohm[1] == 6116);
	/* one channel short, a sign, a gap in a field, an empty field */
	assert(tfadsp_calibration_parse("oplus", "      5917", 10, 2, mohm) < 0);
	assert(tfadsp_calibration_parse("oplus", "     -5917      6116", 20, 2, mohm) < 0);
	assert(tfadsp_calibration_parse("oplus", "     59 17      6116", 20, 2, mohm) < 0);
	assert(tfadsp_calibration_parse("oplus", "                6116", 20, 2, mohm) < 0);
	/* a format it does not know */
	assert(tfadsp_calibration_parse("pixel", "      5917      6116", 20, 2, mohm) < 0);
}

static void test_params(void)
{
	/* What set 5.917 and 6.116 ohm on OnePlus 15's module 0x40cc. */
	static const unsigned char want[] = {
		0xcc, 0x40, 0x00, 0x00, 0x21, 0xb9, 0x00, 0x18,
		0x0c, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
		0x00, 0x81, 0x05, 0x05, 0xea, 0xc0, 0x06, 0x1d,
		0xb2, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
	};
	const unsigned int mohm[] = { 5917, 6116 };
	unsigned char out[64];

	assert(tfadsp_re25_params(out, sizeof(out), 0x40cc, mohm, 2) == sizeof(want));
	assert(!memcmp(out, want, sizeof(want)));
	assert(tfadsp_re25_params(out, 16, 0x40cc, mohm, 2) == 0);
}

int main(void)
{
	test_conf();
	test_calibration();
	test_params();
	printf("tfadsp-calibration: all tests passed\n");
	return 0;
}
