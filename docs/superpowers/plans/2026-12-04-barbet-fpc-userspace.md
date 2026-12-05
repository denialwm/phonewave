# Barbet FPC1020 Userspace Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Enroll, verify, list and delete fingerprints through fprintd on the Pixel 5a, using the kernel driver from the companion plan and the FPC trusted application.

**Architecture:** A new `fpc` worker speaks the existing UFW1 records behind the shared helper, talks to `/dev/fpc_qsee`, serves the TA's file-service listener from `/dev/fpc_qsee_listener`, and asks Denial's root-only enroll broker for the authorization token. The shared libfprint driver gains one discovery entry, and an idle contact child satisfies the helper's DFP1 handshake.

**Tech Stack:** C11, the phonewave fingerprint helper (Rust, unchanged), libfprint, fprintd, systemd packaging, UFW1/DFP1, QSEECOM TAC, Denial's NXEA1 enroll broker.

**Spec:** `/home/bronson/Projects/linux-perpetua/docs/superpowers/specs/2026-12-04-barbet-fingerprint-design.md`

## Global Constraints

- Branch `barbet/fingerprint-fpc` in its own worktree, based on `upstream/main`. Do not touch other worktrees.
- The helper does not change. The worker must speak the existing UFW1 records and the existing argv contract.
- No helper change means no new environment variables; the worker finds the broker and storage itself.
- Never write a partition other than `boot_b`. The tail is built on the host and flashed through the tested path.
- Test on the phone before opening the PR and record the tested Image SHA-256.
- No em dashes in commits, comments or the PR description.
- The TA and its data never leave the phone; the HAT is passed opaquely and never logged.

## Review Focus

- A missing broker or a refused group must fail enrollment with a clear error, not a generic capture failure.
- A listener request with no worker must be answered as a failure and the TA call must return.
- Paths from the TA must not escape the template directory.
- The worker must not keep the sensor powered between attempts; closing the node resets it.
- A worker that dies mid-enroll must leave no half-written template and no busy TA.

---

### Task 1: Worker skeleton and discovery

**Files:**
- Create: `services/fingerprint/fpc/fpc-worker.c`
- Create: `services/fingerprint/fpc/fpc-device.h`
- Test: `services/fingerprint/fpc/test-probe.c`

**Interfaces:**
- Consumes: the UFW1 argv contract and the `present()` check shape from `services/fingerprint/jiiov/jiiov-worker.c`.
- Produces: `fpc-worker <probe|open|list|check-enroll|enroll|verify|delete> <sensor.conf> [id]`, `UFF1 result` on probe/open, and a worker that exits 2 on bad arguments or non-root.

- [ ] **Step 1: Write the failing probe test**

Run the worker as a normal user and as root with a fake `/dev/fpc_qsee`; assert exit 2 and no records for the first, and `UFF1 result 0 0` for a root probe when the node and the `fpc-qsee` platform driver exist. Use a temporary `PATH`-independent check like `jiiov`'s `present()`.

- [ ] **Step 2: Run it to verify it fails**

Run: `cc -Wall -Wextra -Werror -o /tmp/test-probe services/fingerprint/fpc/test-probe.c && /tmp/test-probe`
Expected: fails because `fpc-worker` does not exist.

- [ ] **Step 3: Implement the skeleton**

Duplicate the `main()` shape from `jiiov-worker.c`: argument check, `prctl(PR_SET_DUMPABLE, 0)`, duplicate stdout to fd 4 for records, redirect stdout to stderr, install signal handling, and the probe/open path. `present()` checks `/sys/bus/platform/drivers/fpc-qsee` and `/dev/fpc_qsee` (root-owned char device, mode 0600).

- [ ] **Step 4: Run the test again**

Run: `/tmp/test-probe`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add services/fingerprint/fpc/fpc-worker.c services/fingerprint/fpc/fpc-device.h services/fingerprint/fpc/test-probe.c
git commit -m "fpc: add the worker skeleton behind the shared helper"
```

---

### Task 2: TAC transport and sensor control

**Files:**
- Create: `services/fingerprint/fpc/fpc-tac.h`
- Create: `services/fingerprint/fpc/fpc-tac.c`
- Test: `services/fingerprint/fpc/test-tac.c`

**Interfaces:**
- Consumes: `/dev/fpc_qsee` and `include/uapi/linux/fpc_qsee.h` from the kernel plan.
- Produces:
  - `int fpc_open(struct fpc_device *d, const char *config)`
  - `int fpc_command(struct fpc_device *d, uint32_t group, uint32_t cmd, const void *in, size_t in_len, void *out, size_t out_len)`
  - `int fpc_reset(struct fpc_device *d, bool assert)`
  - `int fpc_wait_irq(struct fpc_device *d, uint32_t timeout_ms)`
  - `int fpc_sensor_init(struct fpc_device *d)`, `fpc_arm()`, `fpc_capture()`.

- [ ] **Step 1: Write the failing TAC frame test**

The command block is `{u32 group, u32 cmd, i32 status, ...}` in the page; build a small fake command buffer, encode a group 0x0c cmd 0x01 request, and assert the bytes and the status offset. Assert that a response with status -11 maps to `-EAGAIN` at the API.

- [ ] **Step 2: Run it to verify it fails**

Run: `cc ... test-tac.c fpc-tac.c -o /tmp/test-tac && /tmp/test-tac`
Expected: fails to link or asserts.

- [ ] **Step 3: Implement the transport**

`fpc_command()` fills `struct fpc_qsee_cmd` with the 8-byte header plus the input, calls `FPC_QSEE_IOC_CMD`, and copies the output. `fpc_sensor_init()` sends group `0x0a` cmd 0 and maps `-12` (reset hardware) to a reset plus one retry. `fpc_arm()` sends `0x0a` cmd 3, `fpc_capture()` sends `0x0a` cmd 4 and returns the quality at +16.

- [ ] **Step 4: Run the test again**

Run: `/tmp/test-tac`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add services/fingerprint/fpc/fpc-tac.h services/fingerprint/fpc/fpc-tac.c services/fingerprint/fpc/test-tac.c
git commit -m "fpc: speak the TAC transport and control the sensor"
```

---

### Task 3: The file-service listener

**Files:**
- Create: `services/fingerprint/fpc/fpc-files.c`
- Create: `services/fingerprint/fpc/fpc-files.h`
- Test: `services/fingerprint/fpc/test-files.c`

**Interfaces:**
- Consumes: `/dev/fpc_qsee_listener`; the file-service commands 0x202 open, 0x207 read, 0x208 write, 0x209 close, 0x20a lseek, 0x210 mkdir, 0x217 rename, 0x21c get-errno.
- Produces: a thread `fpc_files_run(struct fpc_device *d, const char *root, volatile sig_atomic_t *stop)` and `fpc_files_stop()`.

- [ ] **Step 1: Write the failing file-service tests**

Cover open of an existing file, open of a missing file returning -1 plus ENOENT through get-errno, read/write/close, a path with `..` rejected, an absolute path outside the root rejected, and a request with no pending call answered as a failure. Model the protocol on `bryanwf/linuxduobench`'s `duo-qsee-listenerd.py` and Qualcomm `minkipc`'s `fs_msg.h`.

- [ ] **Step 2: Run them to verify they fail**

Run: `cc ... test-files.c fpc-files.c -o /tmp/test-files && /tmp/test-files`
Expected: fails to link.

- [ ] **Step 3: Implement the service**

One request at a time: `poll()` the listener node, read `{id, size, data}`, dispatch, write `{id, status, data}`. Real file descriptors; return `-1` in the raw field and the errno through `get-errno` as the TA expects. Paths are rooted under the template directory and normalized; reject any escape.

- [ ] **Step 4: Run the tests again**

Run: `/tmp/test-files`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add services/fingerprint/fpc/fpc-files.c services/fingerprint/fpc/fpc-files.h services/fingerprint/fpc/test-files.c
git commit -m "fpc: serve the trusted application's file callbacks"
```

---

### Task 4: Templates, enrollment and the authorization token

**Files:**
- Create: `services/fingerprint/fpc/fpc-templates.c`
- Create: `services/fingerprint/fpc/fpc-authorization.h`
- Test: `services/fingerprint/fpc/test-authorization.c`
- Test: `services/fingerprint/fpc/test-templates.c`

**Interfaces:**
- Consumes: Denial's `/run/fingerprint-enroll/enroll.sock` NXEA1/NXER1 protocol from `services/fingerprint/goodix/goodix-authorization.h`; the TA's template API `(0x0b,0) begin`, `(0x0b,1) enrol`, `(0x0b,2) end`, `(0x0b,3) identify`, `(0x0b,7) list`, `(0x0b,8) delete`, `(0x0b,6) empty DB`, group 2 cmd 11 load DB, group 2 cmd 12 store DB, `(3,2) challenge`, `(3,3) token`.
- Produces: `fpc_enroll()`, `fpc_verify()`, `fpc_list()`, `fpc_delete()` with the UFW1 record shapes from the JIIOV worker.

- [ ] **Step 1: Write the failing authorization test**

Reuse `goodix/test_authorization.c`'s fake socket. Assert the NXEA1 request carries the FPC group ID, the reply must be `NXER1`, a nonzero status is an error, and the 69-byte token comes back unchanged.

- [ ] **Step 2: Write the failing template tests**

A fake TA records the command sequence. Enroll must send reset, sensor init, empty DB or DB load, the challenge, the token, begin, per-sample arm/capture/enrol until remaining is 0, end, and the DB store. Verify must send reset, init, DB load, arm/capture/identify. A TA status 6 (same area) must emit a sample with code 6 and keep the countdown.

- [ ] **Step 3: Run them to verify they fail**

Run: `/tmp/test-authorization` and `/tmp/test-templates`
Expected: fail to link.

- [ ] **Step 4: Implement**

`fpc-authorization.h` mirrors the Goodix header with `FPC_AUTH_SOCKET`, the FPC group ID and the same 69-byte token handoff. The template code follows the JIIOV enroll/verify state machine, but the countdown and acceptance codes come from the FPC TA (status 1 and 5 accepted, 6 same area, 0 complete). Use `(0x0b,6)` for an empty DB when the file is absent, and the listener-backed path when it exists.

- [ ] **Step 5: Run the tests again**

Run: `/tmp/test-authorization` and `/tmp/test-templates`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add services/fingerprint/fpc/
git commit -m "fpc: enroll, verify and store templates through the trusted application"
```

---

### Task 5: Wire the worker to the helper

**Files:**
- Modify: `services/fingerprint/fpc/fpc-worker.c`
- Test: `services/fingerprint/fpc/test-worker.c`

**Interfaces:**
- Consumes: Tasks 2-4.
- Produces: the full argv contract and UFW1 flow.

- [ ] **Step 1: Write the failing flow test**

Drive `fpc-worker enroll <config>` with stdin lines `capture`, `finish`, ... and a fake device; assert the emitted sequence `UFW1 prepared`, `UFW1 captured`, `UFW1 sample ...`, `UFW1 idle`, `UFW1 cleaned`, `UFF1 result 0 <id>`. Repeat for verify (standby, activate, capture, finish) and list/delete.

- [ ] **Step 2: Run it to verify it fails**

Run: `/tmp/test-worker`
Expected: fails.

- [ ] **Step 3: Implement the flow**

Follow `jiiov-worker.c`'s `main()`: verify emits `UFW1 standby` then waits for `activate`; after the operation, close the device (which resets and powers down), emit `UFW1 cleaned` for optical operations, then the metadata records. Start the file-service thread for every operation that can touch the DB.

- [ ] **Step 4: Run the test again**

Run: `/tmp/test-worker`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add services/fingerprint/fpc/fpc-worker.c services/fingerprint/fpc/test-worker.c
git commit -m "fpc: run the UFW1 flow behind the helper"
```

---

### Task 6: libfprint discovery, idle contact and packaging

**Files:**
- Modify: `services/fingerprint/uff/libfprint/uff.c`
- Create: `services/fingerprint/uff/uff-idle-contact.c`
- Modify: `image/recipes/fingerprint-phonewave/PKGBUILD`
- Modify: `services/fingerprint/uff/system/fprintd.conf`

**Interfaces:**
- Consumes: the worker from Task 5.
- Produces: fprintd finds `fpc,fpc1020`, starts the helper with `Worker=fpc`, and `Contact=idle` satisfies DFP1.

- [ ] **Step 1: Add the discovery entry**

In the `id_table`, add `.platform_driver = "fpc-qsee"`, `.platform_compatible = "fpc,fpc1020"`.

- [ ] **Step 2: Write the idle contact**

It emits `DFP1 waiting`, answers `present` with `DFP1 ready 1`, `finish` with `DFP1 stopped 1 0`, and handles `suspend`/`resume` like `uff-touch-contact.c`, without opening any input device.

- [ ] **Step 3: Package and allow the nodes**

Build `fpc-worker` and install it as `fpc-worker`; build the idle contact as `idle`. Add `DeviceAllow=/dev/fpc_qsee rw` and `DeviceAllow=/dev/fpc_qsee_listener rw` to the fprintd drop-in.

- [ ] **Step 4: Build the package**

Run: `image/pack fingerprint-phonewave` (or the repo's package build), then check the installed file list contains `fpc-worker` and `idle`.

Expected: the package builds and installs both.

- [ ] **Step 5: Commit**

```bash
git add services/fingerprint/uff/libfprint/uff.c services/fingerprint/uff/uff-idle-contact.c image/recipes/fingerprint-phonewave/PKGBUILD services/fingerprint/uff/system/fprintd.conf
git commit -m "fpc: teach fprintd to find the sensor"
```

---

### Task 7: Tail content and sensor tail

**Files:**
- Create: `devices/barbet/boot/tail/fingerprint/sensor.conf`
- Modify: `devices/barbet/boot/build-boot.sh`

**Interfaces:**
- Consumes: the TA from the stock `vendor` image and the worker name.
- Produces: the tail carries the TA at `firmware/qcom/sm7250/google/barbet/fpctzappfingerprint.mbn` and `fingerprint/sensor.conf`.

- [ ] **Step 1: Write `sensor.conf`**

```ini
[Sensor]
Id=barbet-fpc1020
Name=FPC1020 (native, experimental)
Templates=5
Worker=fpc
Firmware=qcom/sm7250/google/barbet/fpctzappfingerprint.mbn
Contact=idle

[Storage]
Directory=/var/lib/phonewave-fingerprint/fpc
```

- [ ] **Step 2: Add the TA to `build-boot.sh`**

Install `$VENDOR_FW/fpctzappfingerprint.mbn` into `$FW/qcom/sm7250/google/barbet/`, and add it to the vault's `SHA256SUMS`. The rest of the tail is unchanged.

- [ ] **Step 3: Build and inspect the tail**

Run the local tail build from the boot-tail runbook with the new `sensor.conf` and the TA; `fsck.erofs --extract` must show both files.

- [ ] **Step 4: Commit**

```bash
git add devices/barbet/boot/tail/fingerprint/sensor.conf devices/barbet/boot/build-boot.sh
git commit -m "barbet: carry the fingerprint trusted application in the tail"
```

---

### Task 8: End-to-end on the phone

- [ ] **Step 1: Build the kernel from the companion plan and the tail from Task 7**

Record the image SHA-256.

- [ ] **Step 2: RAM boot first**

Use `fastboot boot` with the new image; the on-disk init is v2-aware. Check the driver binds, the TA starts, both nodes exist and the helper finds the sensor.

- [ ] **Step 3: Enroll**

Run `fprintd-enroll` as the phone user. If the TA rejects the commitment, check whether the broker refused the FPC group; do not bypass it.

- [ ] **Step 4: Verify, list, delete**

`fprintd-verify`, then `fprintd-list`, then delete one print. Check the TA list and fprintd agree.

- [ ] **Step 5: Reboot and verify again**

The template DB must load from the file service and the enrolled finger must match.

- [ ] **Step 6: Record and open the PR**

Add the tested Image SHA-256, the enroll/verify evidence and the reboot result to `record.md`; push `barbet/fingerprint-fpc`; open the PR with a link to the kernel PR.

---

## Self-Review

- Spec coverage: worker, TAC, file service, authorization, templates, helper flow, libfprint, packaging, tail and phone tests are all tasks.
- Step scan: each step names a file or a command and its expected result; the hardware steps are the phone steps.
- Type consistency: `fpc_command`, `fpc_open`, the UFW1 records and the sensor.conf keys match the kernel UAPI and the helper.
- Review Focus: broker failure, listener timeout, path escape, power-down and worker death each have a test or a verification step.
- Proportion: the plan points at the JIIOV, Goodix and Duo implementations for the bodies instead of reproducing them.
