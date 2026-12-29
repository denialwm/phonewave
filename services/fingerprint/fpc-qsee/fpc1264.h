/* SPDX-License-Identifier: LGPL-2.1-or-later */
#ifndef FPC1264_H
#define FPC1264_H

#include <signal.h>

#include "fpc-tac.h"

/* fpcliu transfers its opaque database through group 4. */
int fpc1264_db_load(struct fpc_tac *t, const char *storage);
int fpc1264_db_store(struct fpc_tac *t, const char *storage);
int fpc1264_verify_begin(struct fpc_tac *t);
int fpc1264_wait_lift(struct fpc_tac *t, volatile sig_atomic_t *stop);

#endif
