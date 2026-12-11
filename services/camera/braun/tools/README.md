# braun tools

## chromatix-braun

Turns a phone's stock Qualcomm CamX tuning (`com.qti.tuned.*.bin` from the
vendor or odm partition, `lib64/camera/`) into a braun calibration: the
`[[locus]]`, `[[ccm]]` and `[[shading]]` sections of `braun/<id>.toml`.
Python 3, standard library only.

```sh
tools/chromatix-braun com.qti.tuned.foo.bin --list          # what is in it
tools/chromatix-braun com.qti.tuned.foo.bin > foo.toml      # the calibration
tools/chromatix-braun com.qti.tuned.foo.bin --check-dng DIR NAME
```

`--check-dng` compares the locus and matrices with the neutrals and colour
matrices of the stock DNG profile (`DIR/ColorMatrix1_NAME.txt` for light A,
`ColorMatrix2_NAME.txt` for D65), interpolated as braun does.

Containers 6.0.0 ("Parameter Parser V6.x") and 2.0.0 are read. A container,
module version or payload size the tool does not know is an error, not a
guess. What it takes, by default:

| Section | Module (6.0.0) | Module (2.0.0) |
|---|---|---|
| locus | `refPtV1` 1.0.0, points 10000, 7500, 6500, 5000, 2850, 2300 K | the same |
| ccm | `cc132_ofe_v2` 1.3.2 | `cc13_ipe` 1.3.0 |
| shading | `lsc51_ofe_v2` 5.1.1, each channel over its centre | `lsc40_ife` 4.0.0, else `lsc34_ife` |

Each comes from the module's default mode (no use case or feature override).
Its trigger tree is walked with bright light (`lux_idx` 0), no gain, no DRC,
no HDR and no flash; `--trigger NAME=VALUE` changes any of them, and a
trigger the tool has no rule for must be given when it splits. For shading
the brightest band often holds one map for all lights, so it takes the
nearest band that is split by colour temperature. The header of the output
names the file, modules, symbols and the branch taken.

Some vendors leave Qualcomm's placeholder reference points in `refPtV1` and
calibrate AWB elsewhere. The tool recognises those and warns; then take the
locus from the DNG profile with `--locus-dng DIR NAME`, or by hand.

OPlus (OnePlus, OPPO, realme) phones calibrate AWB in their own
`awb_parameter_<sensor>.bin` (OPlus AWB Core V4, read by `libOpo_awb.so`).
It holds no grey points, but a table from raw R/G and B/G to colour
temperature and duv; `--locus-awb FILE` takes the locus as that table's
duv 0 line at 2300 to 9000 K. A file of another layout is an error.

Add `role`, `rotation` and `[focus]` by hand.
