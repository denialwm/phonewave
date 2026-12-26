// SPDX-License-Identifier: BSD-3-Clause
#include <assert.h>
#include <time.h>
#include "time_msg.h"
int smci_dispatch(void *,size_t);
int main(void) {
    union { unsigned char buffer[TIME_SERVICE_BUF_LEN]; tz_time_getutcsec_rsp_t response; } u={0};
    u.response.cmd_id=TZ_TIME_MSG_CMD_TIME_GET_UTC_SEC;
    assert(smci_dispatch(&u,3)<0);
    time_t before=time(NULL);
    assert(!smci_dispatch(&u,sizeof u));
    assert(!u.response.ret && u.response.time_spec.tv_sec>=before &&
           u.response.time_spec.tv_sec<=time(NULL) && u.response.time_spec.tv_nsec<1000000000);
    puts("PASS short buffer rejected and UTC matched real host time");
}
