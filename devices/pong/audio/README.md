# Audio topology

`Nothing-Phone-2.m4` is the AudioReach topology of the phone's speakers,
derived from `SM8450-HDK.m4` of
[linux-msm/audioreach-topology](https://github.com/linux-msm/audioreach-topology)
(BSD-3-Clause): MultiMedia1 playback to the tertiary MI2S, on its second data
line. `boot/build-boot.sh` builds it with Phonewave's AudioReach macros
(`services/audio/topology`) into `qcom/sm8450/Nothing-Phone-2-tplg.bin`,
which the kernel loads from the tail. The stream gain is capped at -6 dB
(`VOL_CTRL_MAX` 4096, the capped stream subgraph), since the amplifiers have
no speaker protection. The UCM profile that gives PipeWire a sink is
`services/audio/ucm/ucm2/Qualcomm/sm8450/Nothing-Phone-2/`.
