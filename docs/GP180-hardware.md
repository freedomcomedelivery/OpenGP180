# OpenGP180 R5.1 on a physical GP-180

**Build 2026123006 · 720ac244**. We installed the release BIN on the same GP-180 using the publicly distributed R5 updater on an Apple Silicon Mac. The bootloader acknowledged all 360 blocks, VERIFY and FINISH. After boot the pedal reported `OpenGP180-FW-R51` and the expected build ID.

| Observation | Result |
| --- | --- |
| USB telemetry and extended diagnostics | Both reported 81% with charging active. Samples of 2624–2625 ADC counts corresponded to 4145–4146 mV. The charge-compensated voltage estimate was about 4005 mV. This is a voltage-based estimate, without an independent capacity measurement. |
| Power and audio | CH641 status 0x03, flags 0x73, 186 replies for 186 requests. Audio blocks advanced with zero late blocks in the observed interval. |
| Upgrade | P001 active and unedited. NAM 15, IR 10 and User FX 8 remained populated. External EXP calibration and Auto Save survived. No test preset was written. |

Host tests exercise the start-up delay, invalid readings, charger input, separate MASTER and EXP values, plus partial redraws on the standard and custom screens. Both GP-150 builds matched all 93 upstream comparison frames. A simulated ADC sample of 2425 gave 3830 mV and 57% over the ARM USB interface. Saturation returned the display to the unknown state. [Battery implementation](../crates/opengp180-fw/README.md#battery-monitor)

# OpenGP180 R5 on a physical GP-180

**Build 2026123005 · R5 · aab601a4**. One GP-180 and one Apple Silicon Mac. The version printed by the running firmware is independent of the USB MIDI name OpenGP180 C1. [Install R5](gp180/INSTALL.md) · [Player guide](gp180/PLAY.md)

| Check | Observed on the pedal |
| --- | --- |
| Bootloader | The GP-180 accepted 357 of 357 application blocks, acknowledged VERIFY and FINISH and booted R5. One region, kind `0x62`, at `0x38000`, 1,461,938 bytes unpacked. |
| Upgrade from R4 | The exported 1A and 33C presets matched their R4 exports byte for byte. The eight setlists, active song, Auto Save and external EXP calibration were still available. |
| Suite via USB | A transfer interrupted before commit left the slot empty. Subsequent uploads of a NAM model, cabinet IR and the SDK stereo tremolo succeeded. The test exercised three OGL3 layouts, User FX category changes, five parameters, a preset round trip with all three asset references, and switching 1A → 33C → 1A. |
| Digital audio | A 200 Hz test tone was reamped over USB with MASTER at zero and the DAC muted. Both Punky and a chain using NAM, IR and User FX produced processed audio. The latter ran for 150,528 frames at 48 kHz with zero buffer errors and no new late blocks. This measures the digital path. |
| Live Set and switch C | The player confirmed that BPM and MASTER were fully visible. Four Suite Test Fire events at 600 ms intervals produced 100 BPM. A different C assignment was applied and restored. This R5 check exercised the software action. Physical hold C was tested on R4, moving from scene 3 to 4 at 132 BPM. |
| Cold boot with all three files | Power was removed with USB disconnected. Uptime changed from 521.229 s to 7.254 s. Before any new writes, the occupied slots NAM 15, IR 10 and User FX 8 and all 1,856 bytes of library metadata matched, including the five parameter descriptions. Firmware checks data CRCs at boot. The USB comparison covered the metadata, without a raw flash dump. |

## Scope

The BIN and ELF in the R5 release are the files from the hardware test. The Mac executables were packaged from source with local build paths removed. The public USB updater uses the same transfer sequence, adds input checks and is restricted to the current boot layout. The release package was checked offline, including a complete simulated transfer. The repackaged Mac tools were not used to reflash the pedal.

Earlier hardware checks below cover external EXP, charging, clocks, BLE and USB MIDI. We could not verify wired MIDI IN with the Chocolate Plus because we had no known-compatible TRS MIDI cable on hand. R5 lacked the battery reading added in R5.1. GP-150 recovery is incompatible. [Preset transfer formats](gp180/PLAY.md#preset-transfer-formats) are described in the player guide. Long transfers through a virtual CoreMIDI port sometimes timed out during emulator testing. The physical USB run completed.

## Previous versions

The following notes describe the specified builds only. R5 adds library uploads and custom layouts that earlier versions lacked.

### GP-180 hardware check · R3

The GP-180 bootloader acknowledged all 298 blocks, VERIFY and FINISH. The test used firmware `08ab30ba`, build 2026123003, on one pedal connected to a Mac. The USB MIDI label is OpenGP180 C1. The label is independent of the firmware revision.

* The player reported normal orientation and no visible diagonal tearing when switching pages. Moving through GLOBAL → MIDI/EXP → EXP Pedal → Jack 2 left no previous letters. The first USB sample after the manual test showed 913 frames, 4372 TE pulses, zero TE timeouts, resets or recoveries.
* With MASTER at zero, a USB reamp test at 200 Hz and −45 dBFS returned different wet RMS readings for Punky (0.239705) and Clean (0.011495). No late audio block was recorded. This is a digital test.
* The opt-in Suite test on macOS used the desktop app handlers with the real USB link. It read the 99 names, changed a delay parameter and power, order and routing in 33C, then applied a renamed Punky with an S3 override using .ogp. The complete graph and scenes matched after SAVE and a power cycle (1128 + 580 bytes). The test restored the original 33C and selected 1A. Journal generations advanced from 8 to 9 to 10. Auto Save was on. External EXP calibration remained 252–3352.
* Two passes across all 99 slots, before and after the transfer, matched the expected graph, scene and D5 checksums. Each pass applied 105 of 107 USB messages. The two intentional out-of-range Program Changes 99 and 127 were rejected.
* The GP-150 IR and NAM library commands are unsupported. No new claim about TRS, BLE, analog output or battery telemetry follows from this USB run.

### GP-180 compatibility notes for R1

R1 keeps the E5 control and audio paths and the same nine-slot journal. The EJ diagnostic build temporarily added IRQ20 telemetry. With the 3.5 to 6.35 mm cable and a Chocolate Plus, reconnecting the plug produced UART errors. Pressing B three times with a stationary cable produced no new IRQ and no received byte. A known-compatible TRS MIDI cable was unavailable, so this test is inconclusive.

With the controller on battery, the Mac MIDI driver disconnected from FootCtrlPlus, and GP-180 BT enabled before restarting the controller, EJ applied all 14 in-range Program Changes over direct BLE MIDI. The last three selected 1A, 1C and 1B. PC 46 arrived outside the supported range and left the active slot unchanged. Separate Mac tests passed 14 numbered CCs, 5 preset and bypass changes, and 27 SysEx replies.

### GP-180 hardware check · E5

One GP-180 on macOS. Firmware source `bf9ef106`, upstream `8655e3b0`. The screen shows GP180 E5. The application keeps the USB name OpenGP180 E1 and revision 0407.

| Test | Observation |
| --- | --- |
| BIN | 745598 bytes, SHA-256 `f2397cea4d255440b1c955767e564bfc42bb67e3bf309ca307c9d4a03135f324` |
| ELF | 1408228 bytes, SHA-256 `250a82612501b1b0028ef9cdafae42972dd69202bc5e01f454d4a97bd0956705` |
| Bootloader | 250 data acknowledgements, VERIFY and FINISH. Application region at 0x38000. The Mac retained the loader entry and re-enumerated the device after boot |
| Jack 1 | External pedal initially reached about 4–82%. The first calibration (172–3327) reached both 0 and 100% and so did the live parameter. A short 20-count span also passed the current 16-count guard. The operator recalibrated with full travel, recording 252–3352. The toe read around 99–100% |
| CPU | AUTO → ECO 528 → STK 600 → AUTO. CBCMR values eda29124 / edae9124. In AUTO the processor went down to 528 MHz and back up to 600 under load. No clock errors or late blocks |
| PMU | Charge → NoPower → Charge. PMU status 03 → 01 → 03 and 1938 of 1938 replies after the change. One MIDI query timed out as the Mac re-enumerated USB when returning to Charge. Uptime increased normally. No battery current measurement |
| MASTER and audio | First read 35%, moved flag clear. Set CC7 to 0. Zero DAC peak for 1471 blocks with a silent input meter. Digital full-chain test, mask 0xfff, native SnapTone 65BASSC in 2501 of 2501 blocks. Peak 732066 cycles, zero late blocks and audio errors. Identical 1128-byte snapshots of 1A before and after |
| USB and BLE from Mac | PC 1, 2, 0 and CC64 on/off confirmed separately on both inputs. BLE received 14 of 14 numbered messages in order, 27 exact SysEx replies including multi-packet lengths, 4091 MIDI bytes. Read all three banks and checked CRCs |
| Display | 4426 frames, 10 TE timeouts, zero resets or recovery attempts |
| Auto Save | Enabled on the panel. Two edits to 1C (SnapTone output 50 → 47 → 46%) coalesced into one background commit at generation 10. Further BLE activity on 1A including CC23 brought the journal to generation 13 |
| Cold boot | Uptime reset. Generation 13 loaded, Auto Save on, calibration 252–3352, MASTER 0 before sending MIDI. Read 46% from 1C, restored 50% and verified another commit at generation 14. Returned to 1A |
| Chocolate Plus setup | GP-180 Jack 1 set to MIDI IN. The UART received zero bytes while BLE applied 101 messages, including CC20, CC21 and CC23. Those counts do not measure physical presses. On macOS, CubeSuite 2.8.7 identified the SINCO device as FootCtrlPlus. The controller was configured for Expression Pedal and Advanced custom mode 1. Changed to TRS-MIDI and Program change A. Restored three affected values in 1A and verified all 1128 bytes of the exported preset |
| Controller USB | After the first selection there were six more CC messages. Restored 1A and checked its export again. After reapplying the settings, CoreMIDI on the Mac received C0 01, C0 02, C0 00 from SINCO. The operator reported 1B, 1C, 1A. During this run pedal telemetry showed 1A only and zero UART bytes |
| TRS in isolation | Chocolate Plus on battery. USB connected only to the GP-180, BT off on GP-180, Jack 1 MIDI IN, Omni, All. The controller displayed 1 when pressing B. The GP-180 stayed on 1A, UART bytes and errors remained zero. This test did not demonstrate a working wired input |
| Direct USB HOST | Over the interval disconnected from the Mac, GP-180 USB counters went from 9/9 to 16/16, seven received and applied messages, last PC 3. The pedal was on 2B when the Mac reconnected. BLE 107/107 and TRS 0/0 stayed unchanged. No reboot or audio errors. The host-side sequence of intermediate selections was not captured |

Run `scripts/gp180.sh check` for host and ARM tests. The [TRS panel test](../crates/opengp180-fw/emulator/trs_controls.py) drives the virtual panel on the firmware ELF, checks Jack 1 multiplexing, IRQ20 and a sequence of PC and CC messages. The [Mac probe](../scripts/gp180-probe.m) reads reports 41, 43 and 45 directly from the pedal.

### GP-180 hardware check · E4

One GP-180 on macOS was tested with source commit `a34a4cef875541208a3055a2b642f08c07f88840`, built from OpenGP150 `8655e3b0`. Rust 1.99.1, thumbv7em-none-eabihf, identity a34a4cef / 0.6.2-hotfix.2, GP-180 V1.1.1 package template. The screen shows GP180 E4. To maintain interoperability, USB still reports OpenGP180 E1 (0407), and the LCD driver retains the LCD2 diagnostic protocol.

| Test | Result |
| --- | --- |
| BIN | 729651 bytes, SHA-256 `8c3be518eee2f92ef2e0084e6f7a2c6d76443e61a5788a6f4ff17cb3dde2e2e8` |
| ELF | 1404496 bytes, SHA-256 `932ed70a7e6c84186c2ec6ad2e202370e8dbf2229a86fe022d882b5065b3aabe` |
| Bootloader | 247 individual data acknowledgements, VERIFY and FINISH on the first attempt. One application region at 0x38000. The Mac retained the old USB entry after startup, so this device was re-enumerated |
| USB audio | 48000 Hz, 150016 frames, zero host buffer errors. 200 Hz input at −45 dBFS. Wet RMS 0.030104, reference RMS 0.003948 |
| Full chain | Mask 0xfff. Factory SnapTone 0 (65BASSC) active on 2497 of 2497 measured blocks. Maximum interrupt cost 727582 of 800000 cycles, zero late blocks or audio errors |
| USB MIDI | PC 0, 1 and 2 and CC64 on/off confirmed. Restored 1A with bypass off. Both 1128-byte parameter snapshots matched each other and the previous E3 reference |
| MASTER | First USB read 35%, moved flag clear. Set CC7 to zero before testing. Measured zero DAC peak for 1466 blocks. The input meter was also zero. This does not establish analog mute in headphones |
| Panel | The operator reported the OpenGP150 appearance, the SAVE / RENAME PRESET screen and five working modes. The USB capture includes HOME → SAVE → HOME. It did not capture the individual MODE steps |
| Display counters | At 165 s, 783 completed frames, 6478 TE events, zero TE timeouts or resets, maximum frame time 62 ms |
| BLE MIDI | 14/14 numbered CC102 events in order, 27/27 exact SysEx responses (4091 MIDI bytes). Read all three banks with valid CRCs. USB diagnostics recorded 30 inbound and 30 outbound SysEx messages with no retries |

The on-device save test used BACK to cancel. No preset changes were written to flash by the hardware tests. The [ARM emulator](../crates/opengp180-fw/emulator/verify.py) verified the full five-step mode cycle, pixel restoration after a mode notification, editing the slot and name, retry after a simulated storage fault, reboot and journal recovery. The [cross-version test](../crates/opengp180-fw/emulator/journal_compat.py) matched all 81920 bytes of the simulated journal with the E2 and E3 reference images. These results cover short runs on one GP-180. The analog headphone path and physical GP-150 were outside this check.

The build and offline checks use the tools in this repository. The physical tests use the development GP-180 updater and USB/BLE diagnostics outside this tree. Use the GP-180 procedure for the target device.
