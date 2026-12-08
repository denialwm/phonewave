/* SPDX-License-Identifier: MIT */
#ifndef LPI_GATE_MIXER_H
#define LPI_GATE_MIXER_H

#include "config.h"

/* Apply all configured ALSA mixer controls on cfg->card. */
int lpi_mixer_apply(const struct lpi_config *cfg);

#endif /* LPI_GATE_MIXER_H */
