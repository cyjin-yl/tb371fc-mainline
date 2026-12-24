# Proprietary parts: what is left, and what can be opened

Checked on 2026-12-23 against the running tablet (7.3.10), this repository, [tb371fc-index](https://github.com/cyjin-yl/tb371fc-index) and `linux-firmware`. The state of our own code, the NPU, the sensors and the fingerprint reader is from 2026-12-25. "Not checked" means exactly that.

## Short answer

- **Most of the firmware cannot be replaced by us.** The images for the DSPs, video, the GPU secure mode and the NPU go through TrustZone, which checks a signature. Open code for them would not start.
- **What can be opened is data and host software:** the speaker tuning, the camera data, and the NPU compiler: ours is open and runs a complete network on the NPU.
- **The camera numbers without a licence are out of our sources.** The tablet makes these files itself from its own vendor partition. They are still in the git history, see [Our own code](#our-own-code-licence-and-origin).

## Who checks what

`qcom_mdt_load()` and `qcom_pas_auth_and_reset()` hand an image to TrustZone, with a number (PAS id) for the block. TrustZone checks the signature and starts the block. Linux cannot start these blocks itself.

- The manufacturer burns the hash of its own certificate into the chip and turns the check on ([Qualcomm, Secure Boot and Image Authentication](https://www.qualcomm.com/content/dam/qcomm-martech/dm-assets/documents/secure-boot-and-image-authentication.pdf)). The Linux GPU driver says the same: such firmware "may be signed with device specific keys".
- **Not checked on this tablet:** which certificate signed each file, and if TrustZone here really refuses other files. We did not read the fuses or the certificates. The "signed by" column below is what the platform normally does.
- An unlocked bootloader does not change this. It only lets another *kernel* start.

## Firmware that TrustZone checks

All of them come from the tablet. None may be committed. "Public file" is the file in `linux-firmware` for the same chip; every one of them **differs** from ours (sha256 compared).

| Part | What it does | Size | Signed by | Public file (`linux-firmware`) | Open replacement |
|---|---|---|---|---|---|
| `adsp.mbn` | Audio DSP: sound cannot work without it | 15.5 MB | Lenovo, expected | `qcom/sm8250/adsp.mbn`, redistributable | no: signature |
| `cdsp.mbn` | Compute DSP | 6.1 MB | Lenovo, expected | `qcom/sm8250/cdsp.mbn`, redistributable | no: signature. Own programs can run *on* it, see below |
| `slpi.mbn` | Sensor DSP | 7.3 MB | Lenovo, expected | `qcom/sm8250/Thundercomm/RB5/slpi.mbn`, redistributable | no: signature |
| `venus.mbn` | Video decoder and encoder | 2.0 MB | Lenovo, expected | `qcom/vpu/vpu20_p4.mbn`, redistributable | no: signature. Software decoding is the only open way |
| `a650_zap.mbn` | Takes the GPU out of secure mode, once at start | 14 KB | Lenovo, expected | `qcom/sm8250/a650_zap.mbn`, redistributable | no: signature. Without it the driver can only write a register that TrustZone normally protects |
| `npu.mdt`, `npu.b00`-`b06` | NPU control program | 1.7 MB | Lenovo, expected | **none** | no: signature |
| `goodixfp.mdt`, `goodixfp.b00`-`b07` | Fingerprint: a program in TrustZone that reads the sensor and compares fingers there | not listed | Lenovo or Goodix, expected | **none** | no: signature, and the sensor's data bus belongs to TrustZone. The driver and the `libfprint` part on the Linux side are ours and open ([fingerprint.md](fingerprint.md)) |

**Public files instead of ours.** If TrustZone accepted the public files, the port would need fewer files from the tablet, and an image could be shared. They would still be closed. It has not been tried. A refused file should only give an error, but an accepted DSP image was built for another board: audio and sensors may break. Try `a650_zap.mbn` first, alone, with the normal image as the way back.

## Firmware that the kernel loads without TrustZone

| Part | What it does | Size | Signature | `linux-firmware` | Open replacement |
|---|---|---|---|---|---|
| `a650_sqe.fw` | GPU command processor microcode | 32 KB | none that the driver uses: it is placed in normal GPU memory | yes, same file as ours | possible, very hard. Mesa has an [assembler and disassembler](https://docs.mesa3d.org/drivers/freedreno.html) for this processor, but no free microcode |
| `a650_gmu.bin` | GPU power controller (a small ARM core) | 42 KB | none that the driver uses: the driver copies it into the block | yes, same file | possible, very hard. A mistake here means wrong GPU voltage and clocks |
| `ath11k/QCA6390/hw2.0/amss.bin`, `m3.bin` | Wi-Fi | 3.6 MB, 267 KB | the chip's own loader may check it. Not checked | yes, same files | no: no free firmware for this chip, no documentation |
| `ath11k/.../board-2.bin` | Wi-Fi radio calibration for many boards | 232 KB | none, data only | yes, same file | not useful: these are measured radio limits |
| `qca/htbtfw20.tlv` | Bluetooth patch | 211 KB | the file format has a signature field. Not checked if the chip uses it | yes, same file | no: a patch for a closed ROM |
| `qca/htnv20.bin` | Bluetooth settings | 6 KB | none, data only | yes, same file | settings only; the address comes from our DT |
| `novatek_ts_tm_fw_6.bin`, `novatek_ts_fw_boe_6.bin` | Touch and pen controller, one per panel maker | 246 KB each | only checksums in the driver. Not known if the chip checks more | **no**, from the tablet | not realistic: no documentation of the chip's processor, and it is needed at every start |
| `tfa98xx.cnt` | Settings for the four TFA9894 speaker amplifiers | 26 KB | CRC only | **no**, from the tablet | **yes, mostly.** [Target 2](#the-three-best-targets-after-the-npu-compiler) |
| `hi1339/tb371fc-init.bin`, `hi1339/tb371fc-modes.bin` | Start table and the two modes of the front camera | 7.9 KB (1984 registers) and two times 90 registers | none | **no**, cut from the stock camera module | **partly: a GPL driver publishes the start table but for 4 registers. The modes are not public as a whole.** [Target 1](#the-three-best-targets-after-the-npu-compiler) |
| `s5k4h7/tb371fc-regs.bin`, `gt9772/tb371fc-regs.bin` | Stock tables of the back camera and its lens. Optional: without them the drivers use MediaTek's GPL values | 152 and 6 registers | none | **no**, cut from the stock camera modules | **done**: the public values are the default |

The redistributable files are free to share, but they are not open source: no source, and the licence is Qualcomm's own.

## Host software and data

| Part | State | Open replacement | Effort | Gain |
|---|---|---|---|---|
| **NPU compiler** (`libhta_hexagon_runtime.so`, `libnpu.so`) | Closed, stays on Android. Our driver, replay and tools are open. | **First version in [`npu/compiler/`](../npu/compiler/README.md)**, written from a format description. It gave equal files for 721 of 723 samples, and MobileNet v1 with its real weights runs on the NPU with every byte right | done for the operations it knows; more are high effort | networks can be made on Linux, and the driver can go upstream, which needs an open user space. See [npu.md](npu.md) |
| Compute DSP programs | Not used yet. FastRPC is open ([kernel driver, library](https://github.com/qualcomm/fastrpc)), and so is the [LLVM compiler for Hexagon](https://github.com/qualcomm/toolchain_for_hexagon). The small loader (`fastrpc_shell_unsigned_3`) is closed, [redistributable for the RB5](https://github.com/linux-msm/hexagon-dsp-binaries), and must match the DSP firmware | Own programs without a signature are meant to work on the CDSP; our DT allows it. Not tried here | medium to high | a second way to run networks with our own code |
| Sensors | The DSP stays closed. On the Linux side: hexagonrpcd, [libssc](https://codeberg.org/DylanVanAssche/libssc) and iio-sensor-proxy, all open, and our `tb-sensors`. The sensor registry comes from the tablet | done, runs on the tablet, with a kernel driver for the cover ([sensors.md](sensors.md)) | - | rotation, light, cover switch |
| Camera tuning | The repository has neutral files (black level only). `tb-camera-files` (TB371FC-6.12 overlay) reads the stock colour matrices on the tablet and writes them to `/etc/libcamera/ipa/simple/` | Yes: measure our own | low | part of target 1 |
| Camera pipeline | libcamera software ISP, open. The closed CamX stack is not used | done | - | - |
| GPU driver, codecs for sound, panel, backlight | Mesa, ALSA, our drivers: open | done | - | - |

## Charger

No firmware file. PM8150B, the MM8013 gauge, the PS5169 redriver and the FSA4480 switch are driven by open drivers. The limits in our DT were taken from the vendor DT ([charging.md](charging.md)); these are facts about the battery. The SMB1390 charge pump is off in the vendor DT too. The pen charger CTN730 has firmware in its own flash; we do not load or change it. Its driver follows published sources.

## Boot chain

| Part | Partition size | Replaceable |
|---|---|---|
| Boot ROM | in the chip | no |
| `xbl`, `xbl_config` (first loader, memory setup) | 3.5 MB, 128 KB | no: checked by the ROM |
| `tz`, `hyp`, `keymaster`, `cmnlib`, `cmnlib64`, `uefisecapp`, `devcfg` (TrustZone, hypervisor, secure apps) | 4 MB, 8 MB, small | no: signed. They keep running under Linux |
| `aop`, `qupfw` (power controller, serial engines) | 512 KB, 80 KB | no: signed |
| `abl` (Android loader, fastboot) | 1 MB | not with our own build: checked by `xbl`. It can *start* an open loader such as U-Boot as if it were a kernel; that adds a step and removes nothing closed |
| Kernel, ramdisk, boot menu, DTB | `recovery_a`, 100 MB | **already ours** |

Never write any of these except `recovery_a` ([device testing](https://github.com/cyjin-yl/tb371fc-index/blob/main/docs/device-testing.md)). A wrong loader makes the tablet unusable, and there is no public repair tool that we could rely on.

Other chips run firmware from their own memory that nobody loads: panel, UFS, SD card, keyboard cover, battery gauge, PMIC. We do not touch it.

## The three best targets after the NPU compiler

Target 1 is half done, target 2 has not been started, target 3 is done but for the old files.

### 1. The cameras: start table, mode tables, colour

- **Done:** no stock table and no stock colour matrix is in the sources any more. `tools/camx-init.py` cuts all of them from the stock files, with SHA-256 checks; [debugging.md](debugging.md) has the commands.
- **Why the modes are not rebuilt from public tables:** for 4208x3120, 47 of the 90 values match MediaTek's GPL-2.0 driver ([OnePlus' kernel](https://github.com/OnePlusOSS/android_kernel_5.10_oneplus_mt6983/blob/HEAD/drivers/misc/mediatek/imgsensor/src/common/v1_1/hi1339_mipi_raw/hi1339mipiraw_Sensor.c)) and 62 match [Samsung's](https://github.com/physwizz/A137f/blob/HEAD/drivers/misc/mediatek/imgsensor/src/common/v1/hi1339_mipi_raw/hi1339mipiraw_setfile.h). A mix would be a table that nobody has tested.
- **Left, first step:** MediaTek's start table has 1980 registers. All of them are in ours, same values, same order; ours has four more, near the end. Load a table without the four and compare a raw frame of a grey card with the present one. If it works, the table can be in the driver under GPL-2.0, with the MediaTek copyright.
- **Then:** try a complete public mode set together with its own start table. Measure our own colour matrices with a colour chart under two or three lights, and write the libcamera sensor helpers.
- **Effort:** days, on the tablet. **Gain:** the front camera needs no file from the tablet.

### 2. The speaker amplifier: driver and `tfa98xx.cnt`

- **Why:** the vendor driver is the largest foreign block in our series (about 33 000 lines, for about a dozen chips, not fit for upstream). The container is one of the few vendor files that nothing signs.
- **What is in it** (counted with the record layout from the GPL driver, `tfa98xx_parameters.h`; no content was looked at): four devices, 11 profiles each. Per amplifier: 24 register fields, 8 commands, one patch of 1012 bytes for the amplifier's DSP, one speaker model (532 bytes). Most profiles add one message (114 bytes) and one volume table (1075 bytes). Two profiles have **no** DSP files, only 1 and 14 register fields.
- **Plan:** a small ASoC driver for TFA9894 only, in the style of upstream [`tfa989x.c`](https://github.com/torvalds/linux/blob/master/sound/soc/codecs/tfa989x.c), which drives older chips of this family. Our own settings go in the driver or a text file. The DSP patch and the speaker model stay closed at first, or the DSP is bypassed.
- **First step:** a read-only script that lists the register fields of the two profiles without DSP files, with the names from the GPL header. From that, decide on paper if a bypass mode is possible.
- **Risk:** the DSP protects the speakers. Without it the level needs a hard limit, and loud playback can destroy a speaker. No sound test without a limit and the owner present.
- **Effort:** two to four weeks for a person. **Gain:** no vendor file for sound output except `adsp.mbn`, a driver that can go upstream.

### 3. The pen charger protocol: done, old files left

- **The problem was:** the header `tb371fc-ctn730-proto.h` says that it was "extracted via read-only disassembly" of the stock kernel. The stock kernel is GPL, but **our rule is that nobody disassembles vendor code**.
- **Now:** patch 0043 has a new driver. It names its sources: the ChromiumOS EC driver (BSD) and Lenovo's published GPL kernel. It deletes the old driver and header.
- **Left:** patch 0001 still adds the old files before 0043 deletes them, and TB371FC-6.12 still has the header. Take them out of patch 0001 when the series is next rebuilt.

Not chosen: GPU microcode, touch firmware, Wi-Fi and Bluetooth. They are large, undocumented, or can damage hardware, and nothing would work better.

## Our own code: licence and origin

The source and commit of every imported driver is in the [import log](import-log.md#where-the-code-comes-from).

| Code | Origin | State |
|---|---|---|
| `npu/`, `npucc-sm8250.c` | written after the GPL `msm_npu` and `npucc-kona` (LineageOS `android_kernel_xiaomi_sm8250`) | SPDX, copyright and origin present. The ioctl headers are MIT and are our own design |
| `npu/compiler/`, `npu/tools/hta/*.py` | ours, clean room | AGPL-3.0-only |
| `npu/tools/capture/msm_npu_abi.h` | the GPL header `msm_npu.h` | SPDX and origin present |
| `nt36523/` (touch) | Novatek, Xiaomi, the sm8150-mainline project | notices kept, source and commit named. One small 6.12 patch, now part of 0001, says that it was checked against a disassembly of the stock kernel: a signed cast for the pen tilt and one more `input_sync()` |
| `tfa98xx-downstream/` | NXP and Goodix, by way of sdm845-mainline | source and commit named. The notice of `tfa.h` and `tfa_service.h` is back. Goes away with target 2 |
| `qcom_pm8150b_charger.c` | written after the vendor's GPL `smb5` driver, with file and lines | Linux Foundation copyright added |
| `ps5169.c` | Esteban Urrutia | SPDX, copyright and author kept |
| `s5k4h7.c` | MediaTek's GPL-2.0 driver | MediaTek copyright added. The eight registers in which stock differs are not in the source |
| `gt9772.c` | address, unlock write and DAC registers as in MediaTek's GPL-2.0 `GT9772AF.c` | MediaTek copyright added. The stock lens settings are not in the source |
| `hi1339.c` | ours | no register table in it |
| `ctn730_charger.c` | see target 3 | SPDX, sources named |
| Panel start sequence, DT values | the stock device tree | named in the commit message. 62 of the 82 different panel writes are in no public driver that we found |
| `tools/asr/npu/` | Alibaba model, Apache-2.0 | `NOTICE` present |
| `prebuilt-android.tar.xz` | our own GPL tools | source in the same directory |
| Scripts, settings, documentation | ours | AGPL-3.0-only |

All three repositories have a `LICENSE` (AGPL-3.0) for our own work, the other texts in `LICENSES/`, and a `REUSE.toml` for files without a licence line. Kernel code stays GPL-2.0. In TB371FC-6.12, the files of the original project by oproskyrin stay under the GPL-2.0 that its author gave them.

No firmware file, vendor library or stock table file (`.bin`, `.mbn`, `.cnt`) is committed in the three repositories (file names checked).

**What is still in the public git history.** Taking the numbers out of the newest version does not take them out of old commits:

| Repository | File | Commits |
|---|---|---|
| tb371fc-mainline | patch 0001: `hi1339_regs.h`, and the old tables in `s5k4h7.c` and `gt9772.c` | from `7be6a2f` until this change |
| tb371fc-mainline | patch 0001: the CTN730 header | from `7be6a2f`, still there (target 3) |
| TB371FC-6.12 | `hi1339_regs.h`, then `0039-media-i2c-hi1339-tb371fc-streaming-driver.patch`: the modes | from `e020235` until this change |
| TB371FC-6.12 | `s5k4h7.c`: eight stock registers | from `10eb1f8`, the first commit, by oproskyrin, until this change |
| TB371FC-6.12 | `gt9772.c`, and the records of round 13: the lens settings | from `97e27f9` until this change |
| TB371FC-6.12 | `hi1339.yaml`, `s5k4h7.yaml`: colour matrices | from `53ea127` until this change |
| TB371FC-6.12 | `tb371fc-ctn730-proto.h` | from `9123637`, still there (target 3) |

These notes describe origin and notices. They are not legal advice.

## Not checked

- Which certificates signed the images, and if this tablet refuses others.
- If the Wi-Fi, Bluetooth and touch chips check a signature themselves.
- If the front camera gives a good picture without the four extra registers.
- If unsigned programs start on this tablet's CDSP.

Sources besides the links above: [`WHENCE` of linux-firmware](https://gitlab.com/kernel-firmware/linux-firmware/-/blob/main/WHENCE), the Linux drivers `adreno_gpu.c`, `a6xx_gpu.c`, `iris_firmware.c` and `btqca.h`.
