# SPDX-License-Identifier: BSD-3-Clause
# Realme GT2 Pro (RMX3301 / ferrari, SM8450) AudioReach topology:
#   hw,0 = MultiMedia1 playback (stereo) -> TERTIARY_MI2S_RX  (dual TFA9874 amps on I2C13, SD1)
#   hw,1 = MultiMedia2 playback (stereo) -> RX_CODEC_DMA_RX_0 (WCD9385 HPHL/HPHR USB-C analog headset)
#   hw,2 = MultiMedia3 capture  (1..2ch) <- TX_CODEC_DMA_TX_3 (WCD9385 AMIC1/AMIC2/AMIC5 mics)
include(`audioreach/audioreach.m4')
include(`audioreach/stream-subgraph.m4')
include(`audioreach/device-subgraph.m4')
include(`util/route.m4')
include(`util/mixer.m4')
include(`audioreach/tokens.m4')
dnl
dnl ---------------------------------------------------------------- streams
dnl MultiMedia1 (hw,0): dual TFA9874 speakers have no ADSP speaker protection,
dnl so cap stream gain at 4096 (-6 dB; 8192 is 0 dB unity).
define(`VOL_CTRL_MAX', `4096')dnl
STREAM_SG_PCM_ADD(audioreach/subgraph-stream-vol-playback-capped.m4, FRONTEND_DAI_MULTIMEDIA1,
	`S16_LE', 48000, 48000, 2, 2,
	0x00004001, 0x00004001, 0x00006001)
dnl
dnl MultiMedia2 (hw,1): WCD9385 USB-C analog headphones, unity gain cap (8192 = 0 dB).
define(`VOL_CTRL_MAX', `8192')dnl
STREAM_SG_PCM_ADD(audioreach/subgraph-stream-vol-playback-capped.m4, FRONTEND_DAI_MULTIMEDIA2,
	`S16_LE', 48000, 48000, 2, 2,
	0x00004002, 0x00004002, 0x00006010)
dnl
dnl MultiMedia3 (hw,2): WCD9385 analog microphones (AMIC1, AMIC2, AMIC5).
STREAM_SG_PCM_ADD(audioreach/subgraph-stream-capture.m4, FRONTEND_DAI_MULTIMEDIA3,
	`S16_LE', 48000, 48000, 1, 2,
	0x00004003, 0x00004003, 0x00006020, `110000')
dnl
dnl ---------------------------------------------------------------- devices
dnl Speakers (TERTIARY_MI2S_RX): top 0x34 (slot 0) and bottom 0x35 (slot 1)
dnl on LPAIF tertiary I2S data line SD1.
DEVICE_SG_ADD(audioreach/subgraph-device-i2s-playback.m4, `Tertiary', TERTIARY_MI2S_RX,
	`S16_LE', 48000, 48000, 2, 2,
	LPAIF_INTF_TYPE_LPAIF, I2S_INTF_TYPE_TERTIARY, SD_LINE_IDX_I2S_SD1, DATA_FORMAT_FIXED_POINT,
	0x00004006, 0x00004006, 0x00006060, `TERTIARY_MI2S_RX')
dnl
dnl Headset (RX_CODEC_DMA_RX_0): WCD9385 HPHL/HPHR via RX macro port 0.
DEVICE_SG_ADD(audioreach/subgraph-device-codec-dma-playback.m4, `RX_CODEC_DMA_RX_0', RX_CODEC_DMA_RX_0,
	`S16_LE', 48000, 48000, 2, 2,
	LPAIF_INTF_TYPE_RXTX, CODEC_INTF_IDX_RX0, 0, DATA_FORMAT_FIXED_POINT,
	0x00004007, 0x00004007, 0x00006070)
dnl
dnl Microphones (TX_CODEC_DMA_TX_3): WCD9385 ADCs via TX macro port 3.
DEVICE_SG_ADD(audioreach/subgraph-device-codec-dma-capture.m4, `TX_CODEC_DMA_TX_3', TX_CODEC_DMA_TX_3,
	`S16_LE', 48000, 48000, 1, 2,
	LPAIF_INTF_TYPE_RXTX, CODEC_INTF_IDX_TX3, 0, DATA_FORMAT_FIXED_POINT,
	0x00004009, 0x00004009, 0x00006090)
dnl
dnl ---------------------------------------------------------------- mixers
STREAM_DEVICE_PLAYBACK_MIXER(TERTIARY_MI2S_RX, ``TERTIARY_MI2S_RX'', ``MultiMedia1'')
STREAM_DEVICE_PLAYBACK_ROUTE(TERTIARY_MI2S_RX, ``TERTIARY_MI2S_RX Audio Mixer'', ``MultiMedia1, stream0.logger1'')
dnl
STREAM_DEVICE_PLAYBACK_MIXER(RX_CODEC_DMA_RX_0, ``RX_CODEC_DMA_RX_0'', ``MultiMedia2'')
STREAM_DEVICE_PLAYBACK_ROUTE(RX_CODEC_DMA_RX_0, ``RX_CODEC_DMA_RX_0 Audio Mixer'', ``MultiMedia2, stream1.logger1'')
dnl
STREAM_DEVICE_CAPTURE_MIXER(FRONTEND_DAI_MULTIMEDIA3, ``TX_CODEC_DMA_TX_3'')
STREAM_DEVICE_CAPTURE_ROUTE(FRONTEND_DAI_MULTIMEDIA3, ``MultiMedia3 Mixer'', ``TX_CODEC_DMA_TX_3, device120.logger1'')
