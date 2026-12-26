# SPDX-License-Identifier: BSD-3-Clause
# AudioReach topology for the OnePlus 15: the microphones on the WCD9395, and
# the two TFA9865 speaker amplifiers on the primary MI2S, data line SD1,
# 32-bit slots, protected by NXP's TFA DSP modules on the ADSP and followed by
# the vendor's post-processing module, as on stock. The amplifiers send their
# current and voltage back on SD0 (services/audio/topology,
# subgraph-device-i2s-tfadsp-playback.m4). The modules' configuration comes
# from the stock ACDB: boot/build-boot.sh makes it with
# services/audio/voicegen/acdbcal.py and hands it to m4 before this file.
include(`audioreach/audioreach.m4')
include(`audioreach/stream-subgraph.m4')
include(`audioreach/device-subgraph.m4')
include(`util/route.m4')
include(`util/mixer.m4')
include(`audioreach/tokens.m4')

#
# Stream SubGraph for MultiMedia Playback
#
#  ______________________________________________
# |               Sub Graph 1                    |
# | [WR_SH] -> [PCM DEC] -> [PCM CONV] -> [LOG]  |- Kcontrol
# |______________________________________________|
#
dnl Playback MultiMedia1
STREAM_SG_PCM_ADD(audioreach/subgraph-stream-vol-playback.m4, FRONTEND_DAI_MULTIMEDIA1,
	`S16_LE', 48000, 48000, 2, 2,
	0x00004001, 0x00004001, 0x00006001, `110000')
#
# Stream SubGraph for MultiMedia Capture
#
#  _______________________________________________
# |               Sub Graph 3                     |
# | [LOG] -> [PCM CONV] -> [PCM ENC] -> [RD_SH]   |- Kcontrol
# |_______________________________________________|
#
dnl Capture MultiMedia3: the microphones
STREAM_SG_PCM_ADD(audioreach/subgraph-stream-capture.m4, FRONTEND_DAI_MULTIMEDIA3,
	`S16_LE', 48000, 48000, 1, 2,
	0x00004003, 0x00004003, 0x00006020, `110000')
#
# Device SubGraphs for the Primary MI2S playback backend, one graph
#
#         ______________________________________________________
#        |                     Sub Graph 2                      |
# Mixer -| [LOG] -> [MFC] -> [TFADSP_RX] -> [NLC] -> [I2S SD1]  |
#        |______________________________________________________|
#                                 ^ control link
#         ________________________|_____________________________
#        |                     Sub Graph 3                      |
#        | [I2S SD0] -> [TFADSP_TX]                             |
#        |______________________________________________________|
#
dnl The TFA DSP modules, libtfadsp_sb5_5_{rx,tx}.so, and the post-processing
dnl module, nlc_bgth_v1_5.so, at their stock instance IDs; the control link
dnl and its intent as the stock ACDB has them.
define(`TFADSP_RX_ID', `0x1700B911')
define(`TFADSP_TX_ID', `0x1700B912')
define(`TFADSP_POST_ID', `0x11000000')
define(`TFADSP_RX_IID', `0x000040CC')
define(`TFADSP_TX_IID', `0x00004032')
define(`TFADSP_POST_IID', `0x000044FA')
define(`TFADSP_LINK_IID', `0x00006091')
define(`TFADSP_LINK_INTENT', `0x08001231')
define(`TFADSP_SENSE_SD_LINE', SD_LINE_IDX_I2S_SD0)
dnl AMDB_CMD_REGISTER_MODULES payloads, one module each, as the stock ACDB
dnl registers them: ADSP, CAPI v3, generic; the file name, then the entry point.
define(`TFADSP_RX_AMDB', `0x00000054,0x0100101e,0x00000000,0x00000000,
0x00000002,0x00000001,0x00000001,0x00030002,
0x00000002,0x1700b911,0x000e0015,0x00000000,
0x7462696c,0x73646166,0x62735f70,0x5f355f35,
0x732e7872,0x7061636f,0x66745f69,0x70736461,
0x0078725f')
define(`TFADSP_TX_AMDB', `0x00000054,0x0100101e,0x00000000,0x00000000,
0x00000002,0x00000001,0x00000001,0x00030002,
0x00000002,0x1700b912,0x000e0015,0x00000000,
0x7462696c,0x73646166,0x62735f70,0x5f355f35,
0x732e7874,0x7061636f,0x66745f69,0x70736461,
0x0078745f')
define(`TFADSP_POST_AMDB', `0x00000044,0x0100101e,0x00000000,0x00000000,
0x00000002,0x00000001,0x00000001,0x00030002,
0x00000002,0x11000000,0x00030010,0x00000000,
0x5f636c6e,0x68746762,0x5f31765f,0x6f732e35,
0x00636c6e')
dnl Primary MI2S Playback: top amplifier on the left slot, bottom on the right
DEVICE_SG_ADD(audioreach/subgraph-device-i2s-tfadsp-playback.m4, `Primary', PRIMARY_MI2S_RX,
	`S32_LE', 48000, 48000, 2, 2,
	LPAIF_INTF_TYPE_LPAIF, I2S_INTF_TYPE_PRIMARY, SD_LINE_IDX_I2S_SD1, DATA_FORMAT_FIXED_POINT,
	0x00004006, 0x00004006, 0x00006060, `PRIMARY_MI2S_RX')

STREAM_DEVICE_PLAYBACK_MIXER(PRIMARY_MI2S_RX, ``PRIMARY_MI2S_RX'', ``MultiMedia1'')

STREAM_DEVICE_PLAYBACK_ROUTE(PRIMARY_MI2S_RX, ``PRIMARY_MI2S_RX Audio Mixer'', ``MultiMedia1, stream0.logger1'')

#
# Device SubGraph for the microphones: the WCD9395 on the TX macro
#
#             ___________________________
#             |   Sub Graph              |
# [KControl]->| [CODEC DMA] <- [LOG]     |
#             |__________________________|
#
dnl TX_CODEC_DMA_TX_3 Capture: the WCD9395's analog microphones
DEVICE_SG_ADD(audioreach/subgraph-device-codec-dma-capture.m4, `TX_CODEC_DMA_TX_3', TX_CODEC_DMA_TX_3,
	`S16_LE', 48000, 48000, 1, 2,
	LPAIF_INTF_TYPE_RXTX, CODEC_INTF_IDX_TX3, 0, DATA_FORMAT_FIXED_POINT,
	0x00004009, 0x00004009, 0x00006090)

STREAM_DEVICE_CAPTURE_MIXER(FRONTEND_DAI_MULTIMEDIA3, ``TX_CODEC_DMA_TX_3'')

STREAM_DEVICE_CAPTURE_ROUTE(FRONTEND_DAI_MULTIMEDIA3, ``MultiMedia3 Mixer'', ``TX_CODEC_DMA_TX_3, device120.logger1'')
