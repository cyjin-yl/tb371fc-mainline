#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only
"""One-time conversion: the 6.12 source DTS plus every change the device's
running DT (r50) carried, written as source for the 7.3 sm8250.dtsi.

    mkboard-dts.py 6.12/sm8250-lenovo-tb371fc.dts > sm8250-lenovo-tb371fc.dts

The input is TB371FC-6.12 mainline-port/arch/arm64/boot/dts/qcom/
sm8250-lenovo-tb371fc.dts. Its live DT had moved on through decompiled
edits (r40..r50); tools/dtbdiff.py in tb371fc-index lists those changes,
and each one is written below as a source edit. Bring-up leftovers of r50
(diagnostic model name, a debug UART alias) are not carried.
"""
import sys

s = open(sys.argv[1]).read()


def sub(old, new, count=1):
    global s
    n = s.count(old)
    assert n == count, (old[:60], n)
    s = s.replace(old, new)


def after(anchor, text):
    sub(anchor, anchor + text)


# --- root -----------------------------------------------------------------
sub('#include <dt-bindings/usb/pd.h>\n',
    '#include <dt-bindings/sound/qcom,q6afe.h>\n'
    '#include <dt-bindings/sound/qcom,q6asm.h>\n'
    '#include <dt-bindings/usb/pd.h>\n')
sub('#include <dt-bindings/gpio/gpio.h>\n',
    '#include <dt-bindings/gpio/gpio.h>\n'
    '#include <dt-bindings/leds/common.h>\n')
sub('\t\tbootargs = "fw_devlink=permissive clk_ignore_unused pd_ignore_unused";\n',
    '\t\tbootargs = "clk_ignore_unused pd_ignore_unused";\n')
# simple-framebuffer keeps the display clocks up until the DPU takes over
sub('''			format = "a8r8g8b8";
		};''', '''			format = "a8r8g8b8";
			clocks = <&dispcc DISP_CC_MDSS_AHB_CLK>,
				 <&gcc GCC_DISP_HF_AXI_CLK>,
				 <&gcc GCC_DISP_SF_AXI_CLK>,
				 <&dispcc DISP_CC_MDSS_VSYNC_CLK>,
				 <&dispcc DISP_CC_MDSS_MDP_CLK>,
				 <&dispcc DISP_CC_MDSS_BYTE0_CLK>,
				 <&dispcc DISP_CC_MDSS_BYTE0_INTF_CLK>,
				 <&dispcc DISP_CC_MDSS_PCLK0_CLK>,
				 <&dispcc DISP_CC_MDSS_ESC0_CLK>,
				 <&dispcc DISP_CC_MDSS_BYTE1_CLK>,
				 <&dispcc DISP_CC_MDSS_BYTE1_INTF_CLK>,
				 <&dispcc DISP_CC_MDSS_PCLK1_CLK>,
				 <&dispcc DISP_CC_MDSS_ESC1_CLK>;
			power-domains = <&dispcc MDSS_GDSC>;
		};''')

after('''	reserved-memory {
		cont_splash_mem: memory@9c000000 {
			reg = <0x0 0x9c000000 0x0 0x2300000>;
			no-map;
		};
	};
''', '''
	battery: battery {
		compatible = "simple-battery";
		constant-charge-current-max-microamp = <2000000>;
		constant-charge-voltage-max-microvolt = <4400000>;
	};

	/* WCD9380 headset/mic codec on SoundWire; only the internal mic is used. */
	wcd938x: audio-codec {
		compatible = "qcom,wcd9380-codec";
		pinctrl-0 = <&wcd938x_reset_state>;
		pinctrl-names = "default";
		reset-gpios = <&tlmm 32 GPIO_ACTIVE_LOW>;
		#sound-dai-cells = <1>;

		qcom,rx-device = <&wcd938x_rx>;
		qcom,tx-device = <&wcd938x_tx>;
		qcom,micbias1-microvolt = <1800000>;
		qcom,micbias2-microvolt = <1800000>;
		qcom,micbias3-microvolt = <1800000>;
		qcom,micbias4-microvolt = <1800000>;

		vdd-buck-supply = <&vreg_s4a_1p8>;
		vdd-io-supply = <&vreg_s4a_1p8>;
		vdd-mic-bias-supply = <&vreg_bob>;
		vdd-rxtx-supply = <&vreg_s4a_1p8>;
	};

	/* Shared HWEN of the two KTZ8866 backlight drivers (one per panel half). */
	backlight_hwen: regulator-backlight-hwen {
		compatible = "regulator-fixed";
		regulator-name = "tb371fc-backlight-hwen";
		gpio = <&tlmm 54 GPIO_ACTIVE_HIGH>;
		enable-active-high;
		startup-delay-us = <150>;
		pinctrl-0 = <&backlight_hwen_default>;
		pinctrl-names = "default";
		regulator-always-on;
		regulator-boot-on;
	};
''')

# --- sound card -----------------------------------------------------------
s += '''
&sound {
	compatible = "qcom,sm8250-sndcard";
	model = "TB371FC";
	pinctrl-0 = <&pri_tdm_active>;
	pinctrl-names = "default";

	audio-routing = "AMIC1", "MIC BIAS1",
			"TX SWR_ADC0", "ADC1_OUTPUT";

	mm1-dai-link {
		link-name = "MultiMedia1";

		cpu {
			sound-dai = <&q6asmdai MSM_FRONTEND_DAI_MULTIMEDIA1>;
		};
	};

	mm2-dai-link {
		link-name = "MultiMedia2";

		cpu {
			sound-dai = <&q6asmdai MSM_FRONTEND_DAI_MULTIMEDIA2>;
		};
	};

	speaker-dai-link {
		link-name = "Speaker Playback";

		cpu {
			sound-dai = <&q6afedai PRIMARY_TDM_RX_0>;
		};

		platform {
			sound-dai = <&q6routing>;
		};

		codec {
			sound-dai = <&tfa9894_pri_l 0>, <&tfa9894_sec_r 0>,
				    <&tfa9894_sec_l 0>, <&tfa9894_pri_r 0>;
		};
	};

	mic-capture-dai-link {
		link-name = "WCD Internal Mic";

		cpu {
			sound-dai = <&q6afedai TX_CODEC_DMA_TX_3>;
		};

		platform {
			sound-dai = <&q6routing>;
		};

		codec {
			sound-dai = <&wcd938x 1>, <&swr2 0>, <&txmacro 0>;
		};
	};
};

&q6afedai {
	dai@18 {
		reg = <PRIMARY_TDM_RX_0>;
		qcom,tdm-sync-mode = <1>;
		qcom,tdm-sync-src = <1>;
		qcom,tdm-data-out = <0>;
		qcom,tdm-invert-sync = <1>;
		qcom,tdm-data-delay = <1>;
		qcom,tdm-data-align = <0>;
	};
};

&q6asmdai {
	dai@0 {
		reg = <0>;
	};

	dai@1 {
		reg = <1>;
		direction = <Q6ASM_DAI_TX>;
	};
};

&rxmacro {
	status = "okay";
};

&txmacro {
	status = "okay";
};

&vamacro {
	status = "okay";
};

&swr1 {
	status = "okay";

	wcd938x_rx: codec@0,4 {
		compatible = "sdw20217010d00";
		reg = <0 4>;
		qcom,rx-port-mapping = <1 2 3 4 5>;
	};
};

&swr2 {
	status = "okay";

	wcd938x_tx: codec@0,3 {
		compatible = "sdw20217010d00";
		reg = <0 3>;
		qcom,tx-port-mapping = <2 3 4 5>;
	};
};

/* --- cameras ------------------------------------------------------------ */
&camcc {
	status = "okay";
};

&camss {
	status = "okay";

	ports {
		port@0 {
			csiphy0_ep: endpoint {
				data-lanes = <0 1 2 3>;
				remote-endpoint = <&rear_cam_ep>;
			};
		};

		port@1 {
			csiphy1_ep: endpoint {
				data-lanes = <0 1 2 3>;
				remote-endpoint = <&front_cam_ep>;
			};
		};
	};
};

&cci0 {
	status = "okay";
};

&cci0_i2c0 {
	/* rear: Samsung S5K4H7 with GT9772 VCM */
	camera@10 {
		compatible = "samsung,s5k4h7";
		reg = <0x10>;
		clocks = <&camcc CAM_CC_MCLK0_CLK>;
		assigned-clocks = <&camcc CAM_CC_MCLK0_CLK>;
		assigned-clock-rates = <24000000>;
		pinctrl-0 = <&cam_mclk0_default>;
		pinctrl-names = "default";
		reset-gpios = <&tlmm 93 GPIO_ACTIVE_LOW>;
		vdda-supply = <&vreg_l13a_3p0>;
		vddio-supply = <&vreg_l5c_1p8>;
		vddd-supply = <&vreg_l3c_0p8>;
		rotation = <90>;
		orientation = <1>;

		port {
			rear_cam_ep: endpoint {
				data-lanes = <1 2 3 4>;
				link-frequencies = /bits/ 64 <366000000>;
				remote-endpoint = <&csiphy0_ep>;
			};
		};
	};
};

&cci1 {
	status = "okay";
};

&cci1_i2c0 {
	/* front: Hynix HI1339 */
	camera@20 {
		compatible = "hynix,hi1339";
		reg = <0x20>;
		clocks = <&camcc CAM_CC_MCLK1_CLK>;
		assigned-clocks = <&camcc CAM_CC_MCLK1_CLK>;
		assigned-clock-rates = <24000000>;
		pinctrl-0 = <&cam_mclk1_default>;
		pinctrl-names = "default";
		reset-gpios = <&tlmm 92 GPIO_ACTIVE_LOW>;
		dovdd-supply = <&vreg_l5c_1p8>;
		avdd-supply = <&vreg_l4c_1p8>;
		dvdd-supply = <&vreg_l2c_1p2>;
		rotation = <270>;
		orientation = <0>;

		port {
			front_cam_ep: endpoint {
				data-lanes = <1 2 3 4>;
				link-frequencies = /bits/ 64 <624000000>;
				remote-endpoint = <&csiphy1_ep>;
			};
		};
	};
};

&pm8150l_flash {
	status = "okay";

	led-0 {
		function = LED_FUNCTION_FLASH;
		function-enumerator = <0>;
		color = <LED_COLOR_ID_WHITE>;
		led-sources = <1>;
		led-max-microamp = <300000>;
		flash-max-microamp = <1000000>;
		flash-max-timeout-us = <1280000>;
	};

	led-1 {
		function = LED_FUNCTION_FLASH;
		function-enumerator = <1>;
		color = <LED_COLOR_ID_WHITE>;
		led-sources = <2>;
		led-max-microamp = <300000>;
		flash-max-microamp = <1000000>;
		flash-max-timeout-us = <1280000>;
	};
};

&venus {
	firmware-name = "qcom/sm8250/lenovo/tb371fc/venus.mdt";
	status = "okay";
};

/* --- backlight ---------------------------------------------------------- */
&i2c5 {
	clock-frequency = <400000>;
	status = "okay";

	backlight: backlight@11 {
		compatible = "lenovo,tb371fc-ktz8866";
		reg = <0x11>;
		hwen-supply = <&backlight_hwen>;
		lenovo,primary-backlight;
	};
};

&i2c11 {
	clock-frequency = <400000>;
	status = "okay";

	backlight@11 {
		compatible = "lenovo,tb371fc-ktz8866";
		reg = <0x11>;
		hwen-supply = <&backlight_hwen>;
	};
};

/* --- storage, Wi-Fi ------------------------------------------------------ */
&sdhc_2 {
	bus-width = <4>;
	cd-gpios = <&tlmm 14 GPIO_ACTIVE_HIGH>;
	no-mmc;
	no-sdio;
	pinctrl-0 = <&sd_cd_default>;
	pinctrl-names = "default";
	vmmc-supply = <&vreg_l9c_2p7>;
	vqmmc-supply = <&vreg_l6c_2p9>;
	status = "okay";
};

&pcie0 {
	status = "okay";
};

&pcie0_phy {
	status = "okay";
};

&pcieport0 {
	wifi@0 {
		compatible = "pci17cb,1101";
		reg = <0x10000 0x0 0x0 0x0 0x0>;

		vddrfacmn-supply = <&vreg_pmu_rfa_cmn>;
		vddaon-supply = <&vreg_pmu_aon_0p59>;
		vddwlcx-supply = <&vreg_pmu_wlcx_0p8>;
		vddwlmx-supply = <&vreg_pmu_wlmx_0p85>;
		vddrfa0p8-supply = <&vreg_pmu_rfa_0p8>;
		vddrfa1p2-supply = <&vreg_pmu_rfa_1p2>;
		vddrfa1p7-supply = <&vreg_pmu_rfa_1p7>;
		vddpcie0p9-supply = <&vreg_pmu_pcie_0p9>;
		vddpcie1p8-supply = <&vreg_pmu_pcie_1p8>;
	};
};

/* --- charger ------------------------------------------------------------ */
&spmi_bus {
	pmic@2 {
		charger@1000 {
			compatible = "qcom,pm8150b-charger";
			reg = <0x1000>;
			interrupts = <0x2 0x13 0x4 IRQ_TYPE_EDGE_BOTH>,
				     <0x2 0x13 0x6 IRQ_TYPE_EDGE_RISING>;
			interrupt-names = "usbin-plugin", "usbin-src-change";
			monitored-battery = <&battery>;
			qcom,fuel-gauge = <&fuel_gauge>;
		};
	};
};
'''

# --- edits of existing nodes ---------------------------------------------
sub('\tfuel-gauge@55 {', '\tfuel_gauge: fuel-gauge@55 {')

# Speakers: all four TFA9894 on; amps 0x35/0x37 are wired the other way round.
for a in ('34', '35', '36', '37'):
    i = s.index('amplifier@%s {' % a)
    j = s.index('status = "disabled";', i)
    s = s[:j] + 'status = "okay";' + s[j + len('status = "disabled";'):]
sub('sound-name-prefix = "Primary Right";', 'sound-name-prefix = "@PR@";')
sub('sound-name-prefix = "Secondary Right";', 'sound-name-prefix = "Primary Right";')
sub('sound-name-prefix = "@PR@";', 'sound-name-prefix = "Secondary Right";')
sub('''	 * Four TFA9894 N1A1 smart amplifiers share primary TDM. Stock firmware
	 * contains different QS and YC acoustic containers; keep every amplifier
	 * disabled until the fitted speaker variant can be identified in Android.''',
    '''	 * Four TFA9894 N1A1 smart amplifiers share primary TDM. The tuning
	 * container is the device's own, loaded from its firmware partition.''')

# The NB7VPQ904M stand-in is not the fitted redriver (PS5169); keep it off.
sub('''		compatible = "onnn,nb7vpq904m";
		reg = <0x1c>;
''', '''		compatible = "onnn,nb7vpq904m";
		reg = <0x1c>;
		status = "disabled";
''')

# Display: native dual-DSI DSC panel (Tianma NT36532), KTZ8866 backlight.
sub('''/*
 * The native panel path is intentionally disabled for the first simplefb
 * bring-up. TB371FC ships with either a BOE or Tianma NT36532 command table;
 * the exact fitted variant must be identified before this node is enabled.
 */
&mdss_dsi0 {
	vdda-supply = <&vreg_l9a_1p2>;
	qcom,dual-dsi-mode;
	qcom,sync-dual-dsi;
	qcom,master-dsi;
	status = "disabled";

	display_panel: panel@0 {
		compatible = "lenovo,tb371fc-boe-nt36532", "novatek,nt36523";
		reg = <0>;
		vddio-supply = <&vreg_l14a_1p8>;
		reset-gpios = <&tlmm 69 GPIO_ACTIVE_LOW>;
		rotation = <270>;
		status = "disabled";
''', '''/* Dual-DSI, DSC, NT36532 (Tianma); the BOE variant uses its own compatible. */
&mdss_dsi0 {
	vdda-supply = <&vreg_l9a_1p2>;
	refgen-supply = <&refgen>;
	qcom,dual-dsi-mode;
	qcom,sync-dual-dsi;
	qcom,master-dsi;
	status = "okay";

	display_panel: panel@0 {
		compatible = "lenovo,tb371fc-tianma-nt36532", "novatek,nt36523";
		reg = <0>;
		vddio-supply = <&vreg_l14a_1p8>;
		reset-gpios = <&tlmm 69 GPIO_ACTIVE_LOW>;
		pinctrl-0 = <&display_active>;
		pinctrl-names = "default";
		backlight = <&backlight>;
		rotation = <270>;
''')
sub('''&mdss_dsi0_phy {
	vdds-supply = <&vreg_l5a_0p88>;
	status = "disabled";
};''', '''&mdss_dsi0_phy {
	compatible = "lenovo,tb371fc-dsi-phy-7nm";
	vdds-supply = <&vreg_l5a_0p88>;
	status = "okay";
};''')
sub('''	assigned-clock-parents = <&mdss_dsi0_phy DSI_BYTE_PLL_CLK>,
				 <&mdss_dsi0_phy DSI_PIXEL_PLL_CLK>;
	status = "disabled";
};''', '''	assigned-clock-parents = <&mdss_dsi0_phy DSI_BYTE_PLL_CLK>,
				 <&mdss_dsi0_phy DSI_PIXEL_PLL_CLK>;
	refgen-supply = <&refgen>;
	status = "okay";
};''')
sub('''&mdss_dsi1_phy {
	vdds-supply = <&vreg_l5a_0p88>;
	status = "disabled";
};''', '''&mdss_dsi1_phy {
	compatible = "lenovo,tb371fc-dsi-phy-7nm";
	vdds-supply = <&vreg_l5a_0p88>;
	status = "okay";
};''')
sub('''&mdss_mdp {
''', '''&mdss_mdp {
	compatible = "lenovo,tb371fc-dpu";
''')
# DP alt mode needs the PS5169 path, which is not up yet.
sub('''&mdss_dp {
	status = "okay";
};''', '''&mdss_dp {
	status = "disabled";
};''')

# Touch and pen on SE14, linked to the panel for resume ordering.
sub('''/*
 * Stock ZUI uses QUPv3 SE14 for the Novatek NT36532 touch controller and
 * AP500U pen digitizer. Firmware selection and the NT36532 auto-copy loader
 * are implemented, but keep this disabled until a temporary boot validates
 * reset polarity, IRQ signalling and firmware loading on the real hardware.
 */
&spi14 {
	pinctrl-names = "default", "sleep";
	pinctrl-0 = <&qup14_spi_default>;
	pinctrl-1 = <&qup14_spi_sleep>;
	status = "disabled";
''', '''/* QUPv3 SE14: Novatek NT36532 touch controller and AP500U pen digitizer. */
&spi14 {
	pinctrl-names = "default", "sleep";
	pinctrl-0 = <&qup14_spi_default>;
	pinctrl-1 = <&qup14_spi_sleep>;
	status = "okay";
''')
sub('''			"lenovo/tb371fc/novatek_ts_tm_fw_6.bin";

		status = "disabled";
	};''', '''			"lenovo/tb371fc/novatek_ts_tm_fw_6.bin";
		panel = <&display_panel>;
	};''')

# 7.3's pm8150.dtsi no longer carries the PON restart reasons; the stock ABL
# reads them for "reboot recovery" / "reboot bootloader".
sub('&pon_pwrkey {', '/* PON restart reason for recovery and bootloader, as the stock ABL reads it */\n'
    '&pon {\n\tmode-bootloader = <0x2>;\n\tmode-recovery = <0x1>;\n};\n\n&pon_pwrkey {')

# Busses the board does not populate (or populates through other nodes).
for lbl in ('i2c1', 'i2c4', 'i2c19'):
    sub('&%s {\n\tstatus = "okay";\n' % lbl, '&%s {\n\tstatus = "disabled";\n' % lbl)

# USB: peripheral, high speed, until Type-C (PS5169) and the QMP PHY are up.
sub('''&pm8150b_typec {
	status = "okay";''', '''&pm8150b_typec {
	status = "disabled";''')
sub('''	regulator-max-microamp = <3000000>;
	status = "okay";''', '''	regulator-max-microamp = <3000000>;
	status = "disabled";''')
sub('''&usb_1 {
	status = "okay";
};''', '''&usb_1 {
	qcom,select-utmi-as-pipe-clk;
	status = "okay";
};''')
sub('''&usb_1_dwc3 {
	dr_mode = "otg";
	usb-role-switch;
};''', '''&usb_1_dwc3 {
	dr_mode = "peripheral";
	maximum-speed = "high-speed";
	phys = <&usb_1_hsphy>;
	phy-names = "usb2-phy";
};''')
sub('''&usb_1_qmpphy {
	status = "okay";''', '''&usb_1_qmpphy {
	status = "disabled";''')

# SLPI and CDSP stay off: no sensor stack yet; the CDSP is the NPU's host.
sub('''&slpi {
	status = "okay";''', '''&slpi {
	status = "disabled";''')
sub('''&cdsp {
	status = "okay";''', '''&cdsp {
	status = "disabled";''')

# pin states
sub('''&tlmm {
	gpio-reserved-ranges = <40 4>;
''', '''&tlmm {
	gpio-reserved-ranges = <28 4>;

	backlight_hwen_default: backlight-hwen-default-state {
		pins = "gpio54";
		function = "gpio";
		drive-strength = <2>;
		bias-pull-down;
	};

	display_active: display-active-state {
		pins = "gpio33", "gpio77", "gpio78";
		function = "gpio";
		drive-strength = <2>;
		output-high;
		bias-pull-down;
	};

	pri_tdm_active: pri-tdm-active-state {
		sck-pins {
			pins = "gpio138";
			function = "mi2s0_sck";
			drive-strength = <8>;
			bias-disable;
		};

		data0-pins {
			pins = "gpio139";
			function = "mi2s0_data0";
			drive-strength = <8>;
			bias-disable;
		};

		data1-pins {
			pins = "gpio140";
			function = "mi2s0_data1";
			drive-strength = <8>;
			bias-disable;
		};

		ws-pins {
			pins = "gpio141";
			function = "mi2s0_ws";
			drive-strength = <8>;
			bias-disable;
		};
	};

	sd_cd_default: sd-cd-state {
		pins = "gpio14";
		function = "gpio";
		bias-pull-up;
	};

	/* SD card redriver/level-shifter power */
	sd-pwr-hog {
		gpio-hog;
		gpios = <75 GPIO_ACTIVE_HIGH>;
		output-high;
		line-name = "sd-pwr";
	};

	cam_mclk0_default: cam-mclk0-default-state {
		pins = "gpio94";
		function = "cam_mclk";
		drive-strength = <2>;
		bias-disable;
	};

	cam_mclk1_default: cam-mclk1-default-state {
		pins = "gpio95";
		function = "cam_mclk";
		drive-strength = <2>;
		bias-disable;
	};

	wcd938x_reset_state: wcd938x-reset-state {
		pins = "gpio32";
		function = "gpio";
		drive-strength = <16>;
		bias-disable;
	};
''')

# Rails, as the device runs them (camera voltages follow stock).
def rail(label, body_old, body_new):
    sub('\t\t%s {\n' % label + body_old, '\t\t%s {\n' % label + body_new)

def volt(label, node, name, mn, mx, on=False):
    i = s.index('\t\t%s: %s {' % (label, node))
    j = s.index('\t\t};', i)
    blk = s[i:j]
    import re
    nb = re.sub(r'regulator-min-microvolt = <\d+>;', 'regulator-min-microvolt = <%d>;' % mn, blk)
    nb = re.sub(r'regulator-max-microvolt = <\d+>;', 'regulator-max-microvolt = <%d>;' % mx, nb)
    if on:
        nb = nb.replace('\t\t\tregulator-initial-mode', '\t\t\tregulator-always-on;\n\t\t\tregulator-boot-on;\n\t\t\tregulator-initial-mode', 1)
    return i, j, nb

for args in [('vreg_l13a_3p0', 'ldo13', 2800000, 2800000, False),
             ('vreg_l1c_1p8', 'ldo1', 1800000, 1800000, True),
             ('vreg_l2c_1p2', 'ldo2', 1104000, 1104000, False),
             ('vreg_l3c_0p8', 'ldo3', 1200000, 1200000, False),
             ('vreg_l4c_1p8', 'ldo4', 2800000, 2800000, False),
             ('vreg_l5c_1p8', 'ldo5', 1800000, 1800000, False),
             ('vreg_l8c_1p8', 'ldo8', 1800000, 1800000, True),
             ('vreg_l10c_3p0', 'ldo10', 3312000, 3312000, True)]:
    lbl, node, mn, mx, on = args
    i, j, nb = volt(lbl, node, None, mn, mx, on)
    s = s[:i] + nb + s[j:]

sys.stdout.write(s)
