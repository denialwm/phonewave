# SPDX-License-Identifier: BSD-3-Clause
# Copyright, Linaro Ltd, 2023
include(`audioreach/audioreach.m4')
include(`audioreach/stream-subgraph.m4')
include(`audioreach/device-subgraph.m4')
include(`util/route.m4')
include(`util/mixer.m4')
include(`audioreach/tokens.m4')
dnl
dnl Nubia RedMagic 11 Pro (nx809j, Kaanapali): the ADSP audio graphs, as
dnl qcom/kaanapali/Nubia-NX809J-tplg.bin. Built as the README says; the
dnl templates in audioreach/ and util/ are Linaro audioreach-topology at
dnl 592149f. Argument order follows the binary the phone shipped with: without
dnl the DisplayPort lines this reproduces it byte for byte.
dnl
dnl How the pieces fit. The kernel (q6apm) builds nothing itself: every path
dnl the ADSP runs is described here, in two halves joined by a mixer.
dnl  - A stream subgraph is one ALSA PCM (hw,N): the host side. Playback takes
dnl    samples from shared memory and makes them PCM the DSP can mix; capture
dnl    does the reverse.
dnl  - A device subgraph is one back end: the hardware side, ending in the
dnl    module that drives an interface (I2S lines, a codec DMA port, the
dnl    DisplayPort). The kernel matches it to a back-end DAI (a dai-link cpu in
dnl    the device tree) by the DAI id.
dnl  - A mixer joins them. Each device has one switch per stream (ALSA control
dnl    NAME Audio Mixer STREAM); a switch on connects that stream to that
dnl    device. The UCM profile sets the switches.
dnl
dnl IDs: each subgraph has a sub-graph and container ID (0x40nn) and its
dnl modules take instance IDs from a start (0x60n0 upward). They must be unique
dnl in the whole topology: the ADSP addresses modules by them.
dnl
dnl Streams, in the kernel PCM order:
dnl   hw,0 = MultiMedia1 playback, the speakers (UCM HiFi verb)
dnl   hw,1 = MultiMedia2 playback, the external display (UCM HDMI device)
dnl   hw,2 = MultiMedia3 capture, the microphones (UCM Mic1-3)
dnl   hw,3 = MultiMedia4 capture, the same inputs, unused by the UCM
dnl Devices:
dnl   PRIMARY_MI2S_RX     the speakers: two AW88461 amplifiers on I2S data line SD1
dnl   RX_CODEC_DMA_RX_0   the headset: the WCD939x HPH outputs (USB-C)
dnl   VA_CODEC_DMA_TX_0   the VA (voice activation) macro input
dnl   TX_CODEC_DMA_TX_3   the microphones: the WCD939x ADCs
dnl   DISPLAY_PORT_RX_0   the external display: USB-C DisplayPort, mdss_dp0
dnl
dnl ---------------------------------------------------------------- streams
dnl STREAM_SG_PCM_ADD(template, front-end DAI, formats, min rate, max rate,
dnl     min channels, max channels, sub-graph ID, container ID,
dnl     first module instance ID, container stack size)
dnl
dnl MultiMedia1 playback (hw,0): the speakers. Shared-memory write endpoint,
dnl PCM decoder, PCM converter, volume (the ADSP stream gain, ALSA control
dnl stream0.vol_ctrl0 MultiMedia1 Playback Volume; the UCM keeps it at unity),
dnl MFC (rate, width and channel conversion to what the device takes), logger.
dnl 16 or 32 bit stereo at 48 kHz. Sub-graph 0x4001, modules from 0x6001.
STREAM_SG_PCM_ADD(audioreach/subgraph-stream-vol-playback.m4, FRONTEND_DAI_MULTIMEDIA1,
	`S16_LE, S32_LE', 48000, 48000, 2, 2,
	0x00004001, 0x00004001, 0x00006001, `110000')
dnl MultiMedia2 playback (hw,1): the same chain, 16 bit stereo at 48 kHz. The
dnl UCM gives it to the external display, so the speakers keep MultiMedia1.
dnl Volume control stream1.vol_ctrl1 MultiMedia2 Playback Volume. Sub-graph
dnl 0x4002, modules from 0x6010.
STREAM_SG_PCM_ADD(audioreach/subgraph-stream-vol-playback.m4, FRONTEND_DAI_MULTIMEDIA2,
	`S16_LE', 48000, 48000, 2, 2,
	0x00004002, 0x00004002, 0x00006010, `110000')
dnl MultiMedia3 capture (hw,2): the microphones. Logger, MFC, PCM converter,
dnl PCM encoder, shared-memory read endpoint. 16 bit, mono or stereo, 48 kHz.
dnl Sub-graph 0x4003, modules from 0x6020.
STREAM_SG_PCM_ADD(audioreach/subgraph-stream-capture.m4, FRONTEND_DAI_MULTIMEDIA3,
	`S16_LE', 48000, 48000, 1, 2,
	0x00004003, 0x00004003, 0x00006020, `110000')
dnl MultiMedia4 capture (hw,3): a second capture stream on the same inputs.
dnl Sub-graph 0x4004, modules from 0x6030.
STREAM_SG_PCM_ADD(audioreach/subgraph-stream-capture.m4, FRONTEND_DAI_MULTIMEDIA4,
	`S16_LE', 48000, 48000, 1, 2,
	0x00004004, 0x00004004, 0x00006030, `110000')
dnl
dnl ---------------------------------------------------------------- devices
dnl DEVICE_SG_ADD(template, name, back-end DAI, format, min rate, max rate,
dnl     min channels, max channels, interface type, interface index,
dnl     data line, data format, sub-graph ID, container ID,
dnl     first module instance ID [, mixer name for the I2S and DP templates])
dnl
dnl Speakers (PRIMARY_MI2S_RX): logger, I2S sink. The LPAIF primary I2S
dnl interface, data line SD1, where the two AW88461 amplifiers listen
dnl (left and right channel). 16 bit stereo, 48 kHz. Sub-graph 0x4006,
dnl modules 0x6060-0x6061.
DEVICE_SG_ADD(audioreach/subgraph-device-i2s-playback.m4, `Primary', PRIMARY_MI2S_RX,
	`S16_LE', 48000, 48000, 2, 2,
	LPAIF_INTF_TYPE_LPAIF, I2S_INTF_TYPE_PRIMARY, SD_LINE_IDX_I2S_SD1, DATA_FORMAT_FIXED_POINT,
	0x00004006, 0x00004006, 0x00006060, `PRIMARY_MI2S_RX')
dnl Headset (RX_CODEC_DMA_RX_0): logger, MFC, codec DMA sink, on the RX macro
dnl port 0 of the RX/TX interface, which feeds the WCD939x headphone
dnl amplifiers. 16 bit stereo, 48 kHz. Sub-graph 0x4007, modules 0x6070-0x6072.
DEVICE_SG_ADD(audioreach/subgraph-device-codec-dma-playback.m4, `RX_CODEC_DMA_RX_0', RX_CODEC_DMA_RX_0,
	`S16_LE', 48000, 48000, 2, 2,
	LPAIF_INTF_TYPE_RXTX, CODEC_INTF_IDX_RX0, 0, DATA_FORMAT_FIXED_POINT,
	0x00004007, 0x00004007, 0x00006070)
dnl VA input (VA_CODEC_DMA_TX_0): codec DMA source, logger, on the VA macro
dnl port 0. 16 bit, mono or stereo, 48 kHz. Sub-graph 0x4008, modules
dnl 0x6080-0x6081.
DEVICE_SG_ADD(audioreach/subgraph-device-codec-dma-capture.m4, `VA_CODEC_DMA_TX_0', VA_CODEC_DMA_TX_0,
	`S16_LE', 48000, 48000, 1, 2,
	LPAIF_INTF_TYPE_VA, CODEC_INTF_IDX_TX0, 0, DATA_FORMAT_FIXED_POINT,
	0x00004008, 0x00004008, 0x00006080)
dnl Microphones (TX_CODEC_DMA_TX_3): codec DMA source, logger, on the TX macro
dnl port 3 of the RX/TX interface, which the WCD939x ADCs (AMIC1, 3 and 4)
dnl feed through the TX decimators. 16 bit, mono or stereo, 48 kHz.
dnl Sub-graph 0x4009, modules 0x6090-0x6091.
DEVICE_SG_ADD(audioreach/subgraph-device-codec-dma-capture.m4, `TX_CODEC_DMA_TX_3', TX_CODEC_DMA_TX_3,
	`S16_LE', 48000, 48000, 1, 2,
	LPAIF_INTF_TYPE_RXTX, CODEC_INTF_IDX_TX3, 0, DATA_FORMAT_FIXED_POINT,
	0x00004009, 0x00004009, 0x00006090)
dnl External display (DISPLAY_PORT_RX_0), not in the shipped topology: logger,
dnl DisplayPort sink (module 0x07001069). The DP sink has no interface type,
dnl index or data line of its own: the kernel takes the DP instance from the
dnl back-end DAI (DAI id 104, the device tree dp-dai-link to mdss_dp0), and the
dnl display controller carries the samples to the display. 16 bit stereo,
dnl 48 kHz, as upstream gives its DisplayPort boards. Sub-graph 0x400a, modules
dnl 0x60a0-0x60a1: IDs the shipped graphs do not use, so theirs stay as they
dnl were.
DEVICE_SG_ADD(audioreach/subgraph-device-display-port-playback.m4, `DISPLAY_PORT_RX_0', DISPLAY_PORT_RX_0,
	`S16_LE', 48000, 48000, 2, 2,
	0, 0, 0, DATA_FORMAT_FIXED_POINT,
	0x0000400a, 0x0000400a, 0x000060a0, `DISPLAY_PORT_RX_0')
dnl
dnl ---------------------------------------------------------------- mixers
dnl A playback MIXER gives a device one switch per stream; its ROUTE lines tie
dnl each switch to the stream subgraph last module (streamN.logger1). A
dnl capture MIXER gives a stream one switch per device, routed from the device
dnl subgraph last module (deviceDAI.logger1). The kernel opens a stream with
dnl every device whose switch is on.
dnl
dnl Speakers: PRIMARY_MI2S_RX Audio Mixer MultiMedia1 / MultiMedia2. The UCM
dnl HiFi verb turns MultiMedia1 on.
STREAM_DEVICE_PLAYBACK_MIXER(PRIMARY_MI2S_RX, ``PRIMARY_MI2S_RX'', ``MultiMedia1'', ``MultiMedia2'')
dnl Headset: RX_CODEC_DMA_RX_0 Audio Mixer MultiMedia1 / MultiMedia2.
STREAM_DEVICE_PLAYBACK_MIXER(RX_CODEC_DMA_RX_0, ``RX_CODEC_DMA_RX_0'', ``MultiMedia1'', ``MultiMedia2'')
STREAM_DEVICE_PLAYBACK_ROUTE(PRIMARY_MI2S_RX, ``PRIMARY_MI2S_RX Audio Mixer'', ``MultiMedia1, stream0.logger1'', ``MultiMedia2, stream1.logger1'')
STREAM_DEVICE_PLAYBACK_ROUTE(RX_CODEC_DMA_RX_0, ``RX_CODEC_DMA_RX_0 Audio Mixer'', ``MultiMedia1, stream0.logger1'', ``MultiMedia2, stream1.logger1'')
dnl Capture: MultiMedia3 Mixer and MultiMedia4 Mixer, each with a VA_CODEC_DMA_TX_0
dnl and a TX_CODEC_DMA_TX_3 switch. The UCM HiFi verb turns MultiMedia3 Mixer
dnl TX_CODEC_DMA_TX_3 on: the microphones into hw,2.
STREAM_DEVICE_CAPTURE_MIXER(FRONTEND_DAI_MULTIMEDIA3, ``VA_CODEC_DMA_TX_0'', ``TX_CODEC_DMA_TX_3'')
STREAM_DEVICE_CAPTURE_MIXER(FRONTEND_DAI_MULTIMEDIA4, ``VA_CODEC_DMA_TX_0'', ``TX_CODEC_DMA_TX_3'')
STREAM_DEVICE_CAPTURE_ROUTE(FRONTEND_DAI_MULTIMEDIA3, ``MultiMedia3 Mixer'', ``VA_CODEC_DMA_TX_0, device110.logger1'', ``TX_CODEC_DMA_TX_3, device120.logger1'')
STREAM_DEVICE_CAPTURE_ROUTE(FRONTEND_DAI_MULTIMEDIA4, ``MultiMedia4 Mixer'', ``VA_CODEC_DMA_TX_0, device110.logger1'', ``TX_CODEC_DMA_TX_3, device120.logger1'')
dnl External display: DISPLAY_PORT_RX_0 Audio Mixer MultiMedia1 / MultiMedia2,
dnl after the shipped mixers. The UCM HiFi verb turns MultiMedia2 on when this
dnl mixer exists; the HDMI device then plays on hw,1, while DP0 Jack says a
dnl display is connected.
STREAM_DEVICE_PLAYBACK_MIXER(DISPLAY_PORT_RX_0, ``DISPLAY_PORT_RX_0'', ``MultiMedia1'', ``MultiMedia2'')
STREAM_DEVICE_PLAYBACK_ROUTE(DISPLAY_PORT_RX_0, ``DISPLAY_PORT_RX_0 Audio Mixer'', ``MultiMedia1, stream0.logger1'', ``MultiMedia2, stream1.logger1'')
