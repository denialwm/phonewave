# trusty-keymaster

Brings Trusty's Keymaster up as Android's Keymaster HAL does at boot, for
phones whose TEE is Trusty. Until then Keymaster has no OS version or patch
level to bind keys to, and no shared HMAC key: Trusty's Gatekeeper cannot
sign a PIN's auth token, and the fingerprint sensor's trusted app cannot
check one.

`trusty-keymaster OS_VERSION OS_PATCHLEVEL VENDOR_PATCHLEVEL` follows the
Android Open Source Project's trusty Keymaster HAL
(`system/core/trusty/keymaster`, Apache License 2.0) and its messages
(`system/keymaster`):

1. `GetVersion2`;
2. `Configure`, with the OS version and patch level;
3. `ConfigureVendorPatchlevel`;
4. the shared HMAC agreement, with Keymaster as its only participant.
   Trusty's other trusted apps take the agreed key from Keymaster.

Nothing of this is kept in Trusty: `trusty-keymaster.service` runs it once
each boot, after `trusty-storage`. Running it again agrees the same key.

## The phone's versions

The unit takes the three numbers from `KEYMASTER_OS_VERSION`,
`KEYMASTER_OS_PATCHLEVEL` and `KEYMASTER_VENDOR_PATCHLEVEL`, which the
phone's tail sets in `trusty-keymaster.service.d/`; without them the unit
fails. Keys are bound to them: they may only ever rise, or every key made
before stops working. A phone takes them from the stock build it was
installed from.

## Install

```sh
make check
make
sudo make install
```
