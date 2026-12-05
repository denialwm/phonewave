# SPDX-License-Identifier: BSD-3-Clause
# Copyright, Linaro Ltd, 2023
include(`audioreach/audioreach.m4')
include(`audioreach/stream-subgraph.m4')
include(`audioreach/device-subgraph.m4')
include(`util/route.m4')
include(`util/mixer.m4')
include(`audioreach/tokens.m4')
dnl
dnl Motorola Edge 40 Pro ("rtwo", SM8550), from upstream sm8550/SM8550-HDK.m4.
dnl hw,0 = MultiMedia1 playback (stereo) -> WSA_CODEC_DMA_RX_0, the two
dnl WSA883x speaker amplifiers on swr0 (stock CODEC_DMA-LPAIF_WSA-RX-0,
dnl 48 kHz 16 bit stereo, resourcemanager_kalama_mtp.xml).
dnl MultiMedia3 capture (one or two channels) <- TX_CODEC_DMA_TX_3, the
dnl WCD938x microphones on swr2 (stock CODEC_DMA-LPAIF_RXTX-TX-3 for the
dnl handset, speaker and headset mics, 48 kHz 16 bit). Instance ids as
dnl upstream SM8550-HDK.m4.
dnl Stock runs these speakers behind the ADSP's speaker protection, which
dnl this graph does not have, so the stream gain is capped at 8192 (0 dB,
dnl the module's unity) instead of upstream's 65535 (+18 dB). The kernel
dnl caps the WSA digital (-3 dB) and PA (0 dB) gains on top, where the UCM
dnl profile sets them. Left is the top speaker, right the bottom one.
define(`VOL_CTRL_MAX', `8192')dnl
dnl
STREAM_SG_PCM_ADD(audioreach/subgraph-stream-vol-playback-capped.m4, FRONTEND_DAI_MULTIMEDIA1,
	`S16_LE', 48000, 48000, 2, 2,
	0x00004001, 0x00004001, 0x00006001, `110000')
dnl
DEVICE_SG_ADD(audioreach/subgraph-device-codec-dma-playback.m4, `WSA_CODEC_DMA_RX_0', WSA_CODEC_DMA_RX_0,
	`S16_LE', 48000, 48000, 2, 2,
	LPAIF_INTF_TYPE_WSA, CODEC_INTF_IDX_RX0, 0, DATA_FORMAT_FIXED_POINT,
	0x00004005, 0x00004005, 0x00006050)
dnl
STREAM_DEVICE_PLAYBACK_MIXER(WSA_CODEC_DMA_RX_0, ``WSA_CODEC_DMA_RX_0'', ``MultiMedia1'')
STREAM_DEVICE_PLAYBACK_ROUTE(WSA_CODEC_DMA_RX_0, ``WSA_CODEC_DMA_RX_0 Audio Mixer'', ``MultiMedia1, stream0.logger1'')
dnl
STREAM_SG_PCM_ADD(audioreach/subgraph-stream-capture.m4, FRONTEND_DAI_MULTIMEDIA3,
	`S16_LE', 48000, 48000, 1, 2,
	0x00004003, 0x00004003, 0x00006020, `110000')
dnl
DEVICE_SG_ADD(audioreach/subgraph-device-codec-dma-capture.m4, `TX_CODEC_DMA_TX_3', TX_CODEC_DMA_TX_3,
	`S16_LE', 48000, 48000, 1, 2,
	LPAIF_INTF_TYPE_RXTX, CODEC_INTF_IDX_TX3, 0, DATA_FORMAT_FIXED_POINT,
	0x00004009, 0x00004009, 0x00006090)
dnl
STREAM_DEVICE_CAPTURE_MIXER(FRONTEND_DAI_MULTIMEDIA3, ``TX_CODEC_DMA_TX_3'')
STREAM_DEVICE_CAPTURE_ROUTE(FRONTEND_DAI_MULTIMEDIA3, ``MultiMedia3 Mixer'', ``TX_CODEC_DMA_TX_3, device120.logger1'')
