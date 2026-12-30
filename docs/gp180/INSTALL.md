# Installing OpenGP180 R5.1 on macOS

[Download R5.1](https://github.com/freedomcomedelivery/OpenGP180/releases/tag/gp180-r5.1) · [Инструкция на русском](INSTALL.ru.md) · [Using the pedal](PLAY.md)

**Only for the Valeton GP-180.** This community firmware changes the application on the pedal. You can lose settings or end up with a pedal that will not start. Save anything you want to keep, including your own presets and original model files. Stock presets are not imported. The return to factory firmware has not been tested here. Keep the [manufacturer’s downloads](https://www.valeton.net/download/) handy.

## 1. Check the package

On an Apple Silicon Mac, download **OpenGP180-R5.1-macOS-arm64.zip** and **SHA256SUMS** from the same release to Downloads. The ZIP contains the BIN, the USB updater and Suite. The standalone BIN and ELF are for people who already have the tools.

```sh
cd "$HOME/Downloads"
grep '  OpenGP180-R5.1-macOS-arm64.zip$' SHA256SUMS | shasum -a 256 -c -
```

Continue only if the ZIP reports `OK`. Double-click the ZIP in Finder. Open Terminal in the extracted folder. If you used the default Downloads folder, run the following.

```sh
cd "$HOME/Downloads/OpenGP180-R5.1"
./gp180-update --dry-run OpenGP180-R5.1.bin --sha256 020bf361f0b6bd886971c4d5db10d24ddb1ba3be9dc822307f8c6601263d1d85
```

Expect **PASS offline GP-180 wire round trip, 360 blocks**. This step uses simulated replies and works without USB. The E1 label identifies the boot format. The firmware version is R5.1. If the check fails, stop.

The Mac executables are ad hoc signed and have no Apple notarization. If macOS blocks a file, review its origin and checksum. You can also build the tools from [the tagged source](https://github.com/freedomcomedelivery/OpenGP180/tree/gp180-r5.1) with Rust and Xcode Command Line Tools. Keep system security enabled.

```sh
cargo build --locked --release -p opengp150 --bin gp150-suite
cargo build --locked --release -p opengp150 --features gp180-update --bin gp180-update
```

The resulting executables are in `target/release/`. Run the updater from the folder with the R5.1 BIN or give it the full path to the BIN.

## 2. Install via USB

1. Turn MASTER fully down, take off headphones and mute your amplifier. Use stable power and a USB data cable directly to the Mac. Connect only one GP-180. Close Suite, DAWs and other MIDI clients.
2. Turn the GP-180 off. Hold **A + B + the pressed PARA knob** while switching it on. Release them when **Force Update** appears. If it does not appear, stop here.
3. With the pedal still in Force Update, run the command below once from the extracted folder. This step writes the application.

```sh
./gp180-update --flash OpenGP180-R5.1.bin --sha256 020bf361f0b6bd886971c4d5db10d24ddb1ba3be9dc822307f8c6601263d1d85
```

4. The offline test runs again. Keep power and USB connected until the **USB** transfer reports **GP-180 Mode 2 VERIFY and FINISH acknowledged**. The earlier simulated PASS alone is insufficient.
5. If still in Force Update after confirmation, switch off for five seconds and start normally with no buttons pressed. Check for **GP180 R5.1**. A fresh bank starts at **1A Punky**. Bring the volume up slowly.

## 3. Open Suite

Start **OpenGP180 Suite** with the pedal in normal mode. Check for **OPENGP180 USB**. Some window titles still read OpenGP150 and the USB MIDI port can say OpenGP180 C1. Use the version on the pedal to identify R5.1. The GP-150 firmware update and recovery tools are incompatible.

If the pedal shows R5.1 but macOS still sees the old bootloader session, close MIDI clients and reconnect USB after the confirmed update. If an actual write fails, keep power connected, save the last USB messages and [report the error](https://github.com/freedomcomedelivery/OpenGP180/issues). Do not repeatedly flash or attempt another model’s recovery procedure.
