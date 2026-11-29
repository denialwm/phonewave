# ucm

The ALSA UCM profiles of the phones' sound cards, laid out as
`/usr/share/alsa/ucm2`, in one package beside Arch's `alsa-ucm-conf`:
`alsa-ucm-phonewave` (`image/recipes/alsa-ucm-phonewave`). ALSA picks a
profile by the card's driver and name, so every phone gets them all and uses
its own.

| Card | Phone |
|---|---|
| `eliza/Motorola-Edge70` | Motorola Edge 70 |
| `sm4250/Motorola-Moto-G42` | Motorola Moto G42 |
| `sm7250/barbet` | Google Pixel 5a |
| `gs101/Pixel 6` | Google Pixel 6 |
| `sm8550/astonsnd` | OnePlus 12R |
| `sm8450/Nothing-Phone-2` | Nothing Phone (2) |
| `sm8250/Xiaomi 11T Pro` | Xiaomi 11T Pro |
| `kaanapali/Nubia-NX809J` | RedMagic 11 Pro |
| `kaanapali/OnePlus-Pad4` | OnePlus Pad 4 |
| `kaanapali/Xiaomi-17` | Xiaomi 17 |
| `sm8750/OnePlus-Pad3` | OnePlus Pad 3 |
| `mt6877_mt6359/oneplus-ivan` | OnePlus Nord CE 2 5G |
| `mt6897_mt6368/tb373fu-audio` | Lenovo Idea Tab Pro |

WirePlumber sets the phones' cards to software volume, except the Pixel 6's
(its call volume is the AoC's)
(`image/rootfs/usr/share/wireplumber/wireplumber.conf.d/51-phone-audio.conf`).
