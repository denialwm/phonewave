# SPDX-License-Identifier: BSD-3-Clause
# AudioReach (q6apm) topology for Xiaomi MIX Flip 2 (bixi, SM8750).
#
# Matches the two DAI links enabled in arch/arm64/boot/dts/qcom/sm8750-xiaomi-bixi.dts:
#   - speaker-dai-link: SECONDARY_TDM_RX_0 -> 3x Cirrus Logic CS35L43
#       speaker_bottom   @0x40 (sound-name-prefix "B")
#       speaker_top_front @0x41 (sound-name-prefix "TF")
#       speaker_top_back  @0x42 (sound-name-prefix "TB")
#     DTS configures qcom,tdm-max-slots = <4>, 32-bit, dout on gpio124 (lane 1).
#   - va-dai-link: VA_CODEC_DMA_TX_0 <- lpass_vamacro 0 (DMIC0..5, qcom,lpi-capture).
#   - Stock FDT marks wcd939x disabled (qcom,wcd-disabled = <1>) and USB-C has no DP alt-mode,
#     so no TX_CODEC_DMA_TX_3, RX_CODEC_DMA_RX_0, or DISPLAY_PORT_RX_0 BE link exists in DT.
#
# PCM mapping:
#   hw,0 = MultiMedia1 playback -> SECONDARY_TDM_RX_0 (capped gain, VOL_CTRL_MAX=8192)
#   hw,1 = MultiMedia2 capture  <- VA_CODEC_DMA_TX_0  (LPASS VA DMIC0..5)
#
# Build options (m4 -I services/audio/topology ...):
#   -D TDM_NSLOTS=8 -D TDM_SLOT_MASK=0xff   switches SECONDARY_TDM_RX_0 to 8-slot TDM
#     using upstream subgraph-device-tdm-playback-sal.m4 (with 8ch L/R MFC table).
#     The DTS dai-tdm-slot-num / dai-tdm-slot-rx-mask must also be 8 slots
#     (q6tdm_set_tdm_slot overrides the endpoint's slots/mask from DT).
#   -D TDM_SYNC_MODE=0 / -D TDM_INVERT=1 / -D TDM_DELAY=1 override TDM framing.
include(`audioreach/audioreach.m4')
include(`audioreach/stream-subgraph.m4')
include(`audioreach/device-subgraph.m4')
include(`audioreach/subgraph.m4')
include(`audioreach/container.m4')
include(`audioreach/module_generic.m4')
include(`audioreach/module_mfc.m4')
include(`audioreach/module_log.m4')
include(`audioreach/module_tdm.m4')
include(`util/route.m4')
include(`util/mixer.m4')
include(`audioreach/tokens.m4')
dnl
ifdef(`TDM_NSLOTS', , `define(`TDM_NSLOTS', `4')')dnl
ifdef(`TDM_SLOT_MASK', , `define(`TDM_SLOT_MASK', `0x0f')')dnl
ifdef(`TDM_SYNC_MODE', , `define(`TDM_SYNC_MODE', `1')')dnl
ifdef(`TDM_INVERT', , `define(`TDM_INVERT', `0')')dnl
ifdef(`TDM_DELAY', , `define(`TDM_DELAY', `0')')dnl
define(`VOL_CTRL_MAX', `8192')dnl

dnl Stream subgraphs (order determines hw,0 and hw,1)
STREAM_SG_PCM_ADD(audioreach/subgraph-stream-vol-playback-capped.m4, FRONTEND_DAI_MULTIMEDIA1,
	`S16_LE', 48000, 48000, 2, 2,
	0x00004001, 0x00004001, 0x00006001, `110000')
STREAM_SG_PCM_ADD(audioreach/subgraph-stream-capture.m4, FRONTEND_DAI_MULTIMEDIA2,
	`S16_LE', 16000, 48000, 1, 2,
	0x00004002, 0x00004002, 0x00006010, `110000')

dnl Speaker device subgraph: SECONDARY_TDM_RX_0 (default 4 slots x 32-bit for 3x CS35L43)
ifelse(TDM_NSLOTS, 8, `
DEVICE_AUDIO_IF_SG_ADD(`audioreach/subgraph-device-tdm-playback-sal.m4',
	`Secondary TDM0', SECONDARY_TDM_RX_0,
	`S32_LE', 48000, 48000, 8, 8,
	LPAIF_INTF_TYPE_LPAIF, I2S_INTF_TYPE_SECONDARY, 0, DATA_FORMAT_FIXED_POINT,
	0x00004006, 0x00004006, 0x00006060, `SECONDARY_TDM_RX_0',
	AUDIO_IF_SYNC_SRC_INTERNAL, AUDIO_IF_CTRL_DATA_OE_DISABLE,
	TDM_SLOT_MASK, TDM_NSLOTS, 32,
	0, TDM_SYNC_MODE, TDM_INVERT, TDM_DELAY,
	0, AUDIO_IF_LANE_MASK_1, 0,
	0, 0, 0)
', `
define(`NAME_PREFIX', `device40')dnl
AR_SUBGRAPH(1, SECONDARY_TDM_RX_0, 0x00004006, APM_SG_PERF_MODE_LOW_LATENCY, APM_SUB_GRAPH_DIRECTION_TX, APM_SUB_GRAPH_SID_AUDIO_PLAYBACK)
AR_CONTAINER(1, 0x00004006, APM_CONTAINER_TYPE_ID_GC, 8192, APM_CONT_GRAPH_POS_STREAM, APM_PROC_DOMAIN_ID_ADSP)
AR_MODULE_GENERIC(1, sal, 1, 1, MODULE_ID_SAL, 0x00006062, 21, 1, 1, 2, 0x00006063)
AR_MODULE_MFC(1, 1, 1, 0x00006063, 1, 1, 1, 2, 0x00006060)
AR_MODULE_LOG(1, 1, 1, 0x00006060, 1, 1, 1, 2, 0x000019ab, 1, 0, 0x00006061)
AR_MODULE_TDM_SINK(1, 1, 1, 0x00006061, 1, 0, 1, 0,
	LPAIF_INTF_TYPE_LPAIF, I2S_INTF_TYPE_SECONDARY, DATA_FORMAT_FIXED_POINT,
	AUDIO_IF_SYNC_SRC_INTERNAL, AUDIO_IF_CTRL_DATA_OE_DISABLE,
	TDM_SLOT_MASK, TDM_NSLOTS, 32,
	TDM_SYNC_MODE, TDM_INVERT, TDM_DELAY,
	AUDIO_IF_LANE_MASK_1, `Secondary TDM0', NONE_IID)
SectionGraph."device40.1 `SECONDARY_TDM_RX_0' Graph" {
	index "1"
	lines [
		"device40.sal1, , `SECONDARY_TDM_RX_0' Audio Mixer"
		"device40.mfc1, , device40.sal1"
		"device40.logger1, , device40.mfc1"
		"device40.tdm_rx1, , device40.logger1"
		"Secondary TDM0 Playback, , device40.tdm_rx1"
	]
}
')dnl

dnl LPASS VA DMIC capture endpoint
DEVICE_SG_ADD(audioreach/subgraph-device-codec-dma-capture.m4, `VA_CODEC_DMA_TX_0', VA_CODEC_DMA_TX_0,
	`S16_LE', 16000, 48000, 1, 2,
	LPAIF_INTF_TYPE_VA, CODEC_INTF_IDX_TX0, 0, DATA_FORMAT_FIXED_POINT,
	0x0000400b, 0x0000400b, 0x000060b0)

dnl Stream <-> Device mixers and routes
STREAM_DEVICE_PLAYBACK_MIXER(SECONDARY_TDM_RX_0, ``SECONDARY_TDM_RX_0'', ``MultiMedia1'')
STREAM_DEVICE_PLAYBACK_ROUTE(SECONDARY_TDM_RX_0, ``SECONDARY_TDM_RX_0 Audio Mixer'', ``MultiMedia1, stream0.logger1'')
STREAM_DEVICE_CAPTURE_MIXER(FRONTEND_DAI_MULTIMEDIA2, ``VA_CODEC_DMA_TX_0'')
STREAM_DEVICE_CAPTURE_ROUTE(FRONTEND_DAI_MULTIMEDIA2, ``MultiMedia2 Mixer'', ``VA_CODEC_DMA_TX_0, device110.logger1'')
