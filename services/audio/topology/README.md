# AudioReach topology macros

The m4 macros every phone's AudioReach (q6apm) topology is built with:
Linaro's [audioreach-topology](https://github.com/linux-msm/audioreach-topology)
(`audioreach/`, `util/`, BSD-3-Clause, `LICENSE.BSD-3-Clause`) at 592149f,
with what Phonewave's phones added:

| Macro file | What |
| --- | --- |
| `module_audio_if.m4`, `subgraph-device-audio-if-*.m4` | QAIF audio interface endpoints, with the `AUDIO_IF_*` values and tokens 262 to 276; defining `DEVICE_AUDIO_IF_HW_INTF_CLK_ATTRI` adds token 281 for `PARAM_ID_HW_INTF_CLK_CFG` |
| `module_pcmdec.m4`, `module_pcmcnv.m4`, `module_wrsh.m4` | Defining `PCM_BITS_PER_SAMPLE` adds token 279 to the module, and `PCM_Q_FACTOR` adds token 280 on the PCM decoder/converter, for opt-in PCM storage formats |
| `subgraph-device-i2s-mfc-playback.m4` | An MFC before the I2S endpoint, converting the stream to the back end's format |
| `module_vol_ctrl_capped.m4`, `subgraph-stream-vol-playback-capped.m4` | The stream gain's control maximum from `VOL_CTRL_MAX`, for amplifiers without speaker protection |
| `module_tdm.m4`, `module_generic.m4`, `subgraph-device-tdm-playback-sal.m4` | TDM endpoints, a generic module, and the SAL, MFC, log and TDM sink speaker graph |
| `module_mfc.m4` `AR_MODULE_MFC_STEREO_TO_8` | Stereo upmixed to eight slots (token 277) |
| `subgraph-device-i2s-tfadsp-playback.m4` | An I2S speaker graph with NXP's TFA DSP speaker protection: the RX module, a post-processing module and the sense path into the TX module, with their control link, AMDB registration, configuration and the RX module's parameter control |

A phone keeps only its own topology file, under `devices/<codename>/audio/`,
and its `boot/build-boot.sh` builds it:

```sh
m4 -I services/audio/topology devices/<codename>/audio/...m4 > PHONE.conf
alsatplg -c PHONE.conf -o PHONE-tplg.bin
```

A phone that needs a macro the library lacks adds it here, never a copy of
the library in its own folder. After a change, every phone's topology must
still build to the same bytes unless the change is meant for it.
