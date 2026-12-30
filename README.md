# OpenGP180

**Open-source firmware and a desktop editor for the GP-180 guitar processor.** This is a hardware port of [GalangKangin’s OpenGP150](https://github.com/GalangKangin/OpenGP150). I built it for my own pedal and tested it there. If you have a GP-180 too, enjoy it, share your patches, and let us know how it goes.

**[Download R5.1](https://github.com/freedomcomedelivery/OpenGP180/releases/tag/gp180-r5.1)** · [Install on macOS](docs/gp180/INSTALL.md) · [Player guide](docs/gp180/PLAY.md) · [Test results](docs/GP180-hardware.md) · [По-русски](docs/GP180.ru.md)

| Signal chain | Stomp | Live Set |
| :---: | :---: | :---: |
| ![Home screen and 12 signal blocks](docs/gp180/01-Home.png) | ![Stomp Deck with tap tempo on C](docs/gp180/23-Stomp.png) | ![Opening Riff with scene and tempo](docs/gp180/27-Setlist.png) |

*R5.1 renderer captures with test presets. A fresh installation opens on 1A Punky.*

**New in R5.1** · The battery percentage appears below MASTER on Home and Live Set, and in Suite. A plus sign means the battery is actively charging. [See how to read the indicator](docs/gp180/PLAY.md#battery).

## What you can play

- **12 blocks** with the OpenGP150 effects and amp models, native SnapTone profiles already on your pedal, user NAM models, cabinet IRs and User FX.
- **33 banks × 3 presets.** The upstream starting layout gives you Punky in 1A and 98 independent copies of the clean patch to make your own.
- **Five footswitch modes.** Switch between Preset, Stomp, Scene, Hybrid and Setlist. Each preset has four scenes. Arrange up to 32 songs in each of eight setlists.
- **Three switches and external EXP.** Tap C for tempo in Live Set or hold it to advance a scene. On fresh Stomp and Hybrid presets, C starts as Tap Tempo and can be reassigned in Suite.
- **Suite over USB.** Edit and transfer presets, map MIDI controls, load 15 NAM models, 10 IRs and 8 User FX, or design three screens in LCD Maker.
- **USB and BLE MIDI.** Use a foot controller for preset changes and continuous control. BLE also supports MIDI feedback and SysEx preset and bank transfers. [MIDI setup and file formats](docs/gp180/PLAY.md#external-pedal-and-midi).

## Before you install

> [!IMPORTANT]
> **GP-180 only.** This is unofficial firmware. Installing it can erase user data or leave the pedal unable to boot. Back up your work first. Use the [GP-180 instructions](docs/gp180/INSTALL.md) and the GP-180 updater. Never use a GP-150 image, installer or recovery procedure on the GP-180.

The [R5.1 release](https://github.com/freedomcomedelivery/OpenGP180/releases/tag/gp180-r5.1) includes the firmware, **Suite and the USB updater for Apple Silicon Macs**, checksums and developer files. The updater installs the BIN. Suite edits the pedal after installation. The Mac apps are locally signed and have no Apple notarization.

R5 and R5.1 were tested on **one physical GP-180**. We checked USB audio, Suite transfers and a cold start with NAM, IR and User FX in memory on R5. On R5.1, Suite reported 81% and active charging. The three library slots were still populated. [See exactly what was tested](docs/GP180-hardware.md). We couldn’t verify **wired MIDI IN over TRS** with a Chocolate Plus because we didn’t have a known-compatible cable on hand.

## For contributors

Start with the [GP-180 build guide](crates/opengp180-fw/README.md). You can run both board builds, LCD checks and the ARM emulator without a pedal or a vendor firmware file. Only packaging a new BIN requires a local factory image.

| Area | Where to look |
| --- | --- |
| Shared DSP, presets, editor and MIDI | [OpenGP150 core](crates/opengp150-core/src) |
| GP-180 controls, display, storage and audio | [Board target](crates/opengp180-fw/src) · [Performance code](crates/opengp150-core/src/performance) |
| Desktop | [Suite](src/ui) · [USB link](src/link.rs) |
| Firmware packaging and transfer | [GP-180 packer](tools/gp180-pack) · [USB updater](src/bin/gp180-update.rs) |
| R5 baseline | [OpenGP150 v0.6.2-hotfix.2](https://github.com/GalangKangin/OpenGP150/tree/8655e3b0c7d0fe06c8053c7e6bd0f39e0e056383) · [Port changes](https://github.com/freedomcomedelivery/OpenGP180/compare/8655e3b0c7d0fe06c8053c7e6bd0f39e0e056383...gp180) |

The default branch is **gp180**. Some internal package names still say GP150 to keep the shared code close to upstream. The GP-150 website, recovery tools and other platform targets in this tree belong to the original project. For a GP-150, use [the upstream releases](https://github.com/GalangKangin/OpenGP150/releases).

[Report a problem or suggest a feature](https://github.com/freedomcomedelivery/OpenGP180/issues) in English or Russian. Include your build number, connection type and steps to reproduce it.

## Thanks

Huge thanks to [GalangKangin](https://github.com/GalangKangin) and everyone who built OpenGP150. Their firmware, DSP, interface and Suite made this port possible. See [upstream credits and sample attributions](CREDITS.md) and the [GPL-3.0-only license](LICENSE). OpenGP180 is an independent community project and is not affiliated with or endorsed by Valeton or any other hardware, amplifier or effects brand.
