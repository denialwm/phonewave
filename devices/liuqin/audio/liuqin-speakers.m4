# SPDX-License-Identifier: BSD-3-Clause
#
# Four-channel 48 kHz S24_LE topology for Xiaomi Pad 6 Pro.
# The builder selects the firmware's legacy TDM sink (0x0700100e) after
# expansion with linux-msm/audioreach-topology commit 2af1f1e.

define(`AR_TOKENS_PCM_FORMAT')dnl
define(`AR_TOKENS_HW_INTF_CLK')dnl
include(`util/util.m4') dnl
include(`audioreach/tokens.m4') dnl
include(`audioreach/audioreach.m4') dnl
include(`audioreach/stream-subgraph.m4') dnl
include(`audioreach/device-subgraph.m4') dnl
include(`util/mixer.m4') dnl
include(`util/route.m4') dnl

dnl The vendor TDM sink expects S24_LE samples in 32-bit Q27 storage.
define(`PCM_BITS_PER_SAMPLE', `32')dnl
define(`PCM_Q_FACTOR', `27')dnl
STREAM_SG_PCM_ADD(`audioreach/subgraph-stream-vol-playback.m4',
	FRONTEND_DAI_MULTIMEDIA1,
	`S24_LE', 48000, 48000, 4, 4,
	0x00004001, 0x00004001, 0x00006001, `110000')
undefine(`PCM_BITS_PER_SAMPLE')dnl
undefine(`PCM_Q_FACTOR')dnl

dnl Legacy TDM sink parameters: LPAIF tertiary interface, internal frame
dnl sync, four 32-bit slots, lane 1 (mask 2), and the vendor interface
dnl clock attribute (PARAM_ID_HW_INTF_CLK_CFG).
define(`DEVICE_AUDIO_IF_HW_INTF_CLK_ATTRI', `4')dnl
DEVICE_AUDIO_IF_SG_ADD(`audioreach/subgraph-device-audio-if-playback.m4',
	`Tertiary TDM0', TERTIARY_TDM_RX_0,
	`S24_LE', 48000, 48000, 4, 4,
	LPAIF_INTF_TYPE_LPAIF, I2S_INTF_TYPE_TERTIARY, 0, DATA_FORMAT_FIXED_POINT,
	0x00004002, 0x00004002, 0x00006020, `TERTIARY_TDM_RX_0',
	AUDIO_IF_SYNC_SRC_INTERNAL, AUDIO_IF_CTRL_DATA_OE_ENABLE,
	0x0f, 4, 32,
	AUDIO_IF_INTF_MODE_TDM, AUDIO_IF_FRAME_SYNC_MODE_SHORT_SYNC,
	AUDIO_IF_CTRL_INVERT_SYNC_PULSE_DISABLE,
	AUDIO_IF_CTRL_SYNC_DATA_DELAY_ENABLE,
	AUDIO_IF_TYPE_QAIF, AUDIO_IF_LANE_MASK_1, 48000,
	AUDIO_IF_I_BIT_CLK_EN, AUDIO_IF_INT_CLK_INVERT,
	AUDIO_IF_EXT_CLK_NORMAL)
undefine(`DEVICE_AUDIO_IF_HW_INTF_CLK_ATTRI')dnl

STREAM_DEVICE_PLAYBACK_MIXER(TERTIARY_TDM_RX_0,
	``TERTIARY_TDM_RX_0'', ``MultiMedia1'')

STREAM_DEVICE_PLAYBACK_ROUTE(TERTIARY_TDM_RX_0,
	``TERTIARY_TDM_RX_0 Audio Mixer'',
	``MultiMedia1, stream0.logger1'')
dnl Onboard mic capture: four analog MEMS mics on WCD938x AMIC1/3/4/5,
dnl SoundWire TX into the TX macro, captured by the ADSP via
dnl TX_CODEC_DMA_TX_3.  The codec-DMA source module (0x07001024) has
dnl calibration records in the vendor ACDB, so unlike the TDM sink no
dnl legacy MID rewrite is needed here.
STREAM_SG_PCM_ADD(`audioreach/subgraph-stream-capture.m4',
	FRONTEND_DAI_MULTIMEDIA2,
	`S16_LE', 48000, 48000, 1, 2,
	0x00004011, 0x00004011, 0x00006011, `110000')

DEVICE_SG_ADD(`audioreach/subgraph-device-codec-dma-capture.m4',
	`TX_CODEC_DMA_TX_3', TX_CODEC_DMA_TX_3,
	`S16_LE', 48000, 48000, 1, 2,
	LPAIF_INTF_TYPE_RXTX, CODEC_INTF_IDX_TX3, 0, DATA_FORMAT_FIXED_POINT,
	0x00004012, 0x00004012, 0x00006031)

STREAM_DEVICE_CAPTURE_MIXER(FRONTEND_DAI_MULTIMEDIA2,
	``TX_CODEC_DMA_TX_3'')

STREAM_DEVICE_CAPTURE_ROUTE(FRONTEND_DAI_MULTIMEDIA2,
	``MultiMedia2 Mixer'',
	``TX_CODEC_DMA_TX_3, device120.logger1'')
