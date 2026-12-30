# OpenGP180 for maintainers

[Русская инструкция](../../docs/GP180.ru.md) · [Offline packer](../../tools/gp180-pack/README.md) · [Compatibility checks](../../.github/workflows/gp180.yml)

This branch adds a GP-180 target to [OpenGP150 v0.6.2-hotfix.2](https://github.com/GalangKangin/OpenGP150/releases/tag/v0.6.2-hotfix.2) at `8655e3b0`. The upstream GP-150 build, recovery package, release workflow, desktop apps and Android app keep their existing entry points. The original project's GP-150 update instructions apply only to GP-150.

**OpenGP180 R5.1.** Based on the E5 hardware profile. The USB product string, revision and boot layout are unchanged. R5 matches the 99 upstream factory presets and inherits R1 device settings. This target includes the synchronized display driver and the upstream OGPB build record. It omits the EJ register probe. See the [physical test record](../../docs/GP180-hardware.md) for the tested configurations and limitations. The wired TRS MIDI receiver has only passed emulation.

## Reproduce the checks without a pedal

From the repository root, use stable Rust with Cargo, a POSIX shell, Python 3.12 and Git. The native test jobs only need Rust. For the ARM tests install the target and the Rust LLVM tools.

```sh
rustup target add thumbv7em-none-eabihf
rustup component add llvm-tools-preview
python3 -m venv target/gp180-venv
target/gp180-venv/bin/python -m pip install unicorn==2.1.4
PYTHON=target/gp180-venv/bin/python scripts/gp180.sh check
```

The command builds both ARM targets, checks that the GP-180 packer rejects a GP-150 ELF and runs host tests of the core with both feature configurations, board controls, radio transport and packer. It executes the GP-180 Thumb code under Unicorn with virtual peripherals. The NOR and two VTSI impulse profiles are generated in memory. No USB, Bluetooth, vendor firmware, keys or captured profiles are needed. The existing GP-150 release workflow still covers desktop tests.

Look in `target/gp180/lcd/` for PNGs decoded from the actual firmware's RGB565 transfers. The script honors `CARGO_TARGET_DIR`. For the GP-150 image comparison, run the following in a Git checkout containing the trusted reference revision.

```sh
python3 -B crates/opengp180-fw/emulator/check_gp150_lcd.py 8655e3b0
```

The comparison loads the reference LCD renderer from Git and uses the same current fixtures, core and fonts on both sides. It checks 93 complete and incremental frames in each configuration. It detects renderer changes, not differences in the underlying data or physical SPI timing. Update the pinned revision in the workflow when adopting intentional upstream UI changes. Avoid running the comparison against untrusted revisions because it compiles the reference Rust source.

### Compare the simulator and existing saves

For the simulator comparison, install Node.js, tar and the Rust WASM target. Run the following from a checkout with the trusted reference commit. The first Cargo command primes the dependency cache for the offline comparison.

```sh
rustup target add wasm32-unknown-unknown
cargo fetch --locked --manifest-path crates/opengp150-wasm/Cargo.toml
node crates/opengp180-fw/emulator/check_gp150_wasm.mjs 8655e3b0
```

The comparison builds both simulators with matching identity fields and compares exported functions, screen IDs, meter readings and 398 full RGBA frames on 11 screens.

If a known E2 ELF is available, run this after the standard checks, using the same Python environment. It edits the amp, saves, restarts, switches versions, compares the entire virtual 80 KiB journal, then boots E2 again. The test only accesses generated NOR images.

```sh
target/gp180-venv/bin/python -B crates/opengp180-fw/emulator/journal_compat.py \
    target/gp180/OpenGP180.elf --e2 /path/to/E2.elf --pack target/release/gp180-pack
```

## Build and package

```sh
scripts/gp180.sh build
scripts/gp180.sh pack /path/to/GP-180.bin target/gp180/OpenGP180.bin
```

The first command writes an unstripped `target/gp180/OpenGP180.elf`. Only the second requires a local unmodified factory GP-180 V1.1.1 image. The [packer](../../tools/gp180-pack/README.md) checks its SHA-256 and creates a single HTFW application region. Choose a new output path if an older package is present. Neither command flashes a device. The temporary raw application is for emulation only.

For an exact source reference, the [R5.1 firmware commit](https://github.com/freedomcomedelivery/OpenGP180/commit/720ac24463c94a68a655a4be0bbf378cf6d7768b) is `720ac244`. Set the following variables **before** the commands above for R5.1. Different build paths and toolchains can change the output bytes. For derivative builds use your own revision and build number. Leave these overrides unset for GP-150 builds.

```sh
export OPENGP150_GIT_HASH=720ac244
export OPENGP150_RELEASE_VERSION=0.6.2+gp180.r5.1 OPENGP150_BUILD_ID=2026123006
export CARGO_TARGET_THUMBV7EM_NONE_EABIHF_RUSTFLAGS="--remap-path-prefix=$HOME=/home/build --remap-path-prefix=$PWD=."
```

For the earlier release use [the R5 build instructions](https://github.com/freedomcomedelivery/OpenGP180/blob/gp180-r5/crates/opengp180-fw/README.md).

Keep the ELF and BIN together. Record the Rust version, source commit, build identity and file hashes. The shared build script uses the Git revision. For a source archive without Git metadata, set `OPENGP150_GIT_HASH` to the eight-character source revision used by the build. To compare GP-150 section sizes use the same revision string and toolchain on both sides.

## Where to make a change

* Change a model, routing, PARA, EQ or quick knob in [the editor](../opengp150-core/src/editor.rs) and the shared model descriptors. Both ARM targets call these functions. The WASM simulator also uses the editor for the actions it implements.
* Change USB recording trim, reamp, tuner reporting or the FX Loop restart sequence in [the audio runtime](../opengp150-core/src/runtime.rs). The board provides buffers and clocks. A host stream restart discards the previous return, waits for eight valid blocks and fades the monitor in over one block.
* Change preset encoding and live scene state in [FwNode](../opengp150-core/src/fw_node/preset.rs). The display and transport share one working bank. [Platform](../opengp150-core/src/performance/rig.rs) defines the foreground access and persistence contract. Its [GP-180 implementation](src/gp180_rig.rs) binds locks, NOR, telemetry and brightness.
* Change USB packet parsing and MIDI message lengths in [MIDI](../opengp150-core/src/midi.rs). The optional [performance profile](../opengp150-core/src/performance/mod.rs) supplies the three-switch behavior, D5 patch exchange and the legacy audio engine. This profile is compiled for GP-180. Moving it into a host-testable module leaves GP-150 defaults intact.

## Panel and LCD checks

The same `render_ui_frame` draws every page on both targets. MODE cycles once through five footswitch modes. BT toggles the module in place. Tap DRUM for play and stop, hold for its menu. SAVE opens the standard sixteen-character name editor. K2 selects P001 through P099, mapped to 1A through 33C. BACK discards the draft. A failed NOR commit leaves it open for retry.

`GP180_UI_CAPTURE=target/gp180/views cargo test --release --locked -p opengp150-core --features gp180-board --lib performance::ui` captures the renderer in PPM format. Use an absolute capture path for a specific output directory. The ARM suite compares the original screen with the frame after cycling modes, after a cancelled rename and after an injected NOR failure. The boot display initially uses the upstream background color. Timing and the difference between prepared and sent frames stay in the board driver.

## Presets and storage

R5 uses the original factory bank. P001 (1A) is Punky and P002–P099 (1B through 33C) are independent copies of the upstream Clean sound named OpenGP150 Bank. The shared DSP slot order is translated to physical GP-180 keys once at boot. A saved preset takes precedence. In Factory mode PC 0–2 selects A/B/C in the current bank, CC 0 (0–32) chooses a bank for the next relative PC on that channel and input, and PC 3–98 selects 2A through 33C directly. Custom mode uses the upstream MIDI mappings. The [Setlist view](../../docs/GP180-setlist.ru.md) has eight lists of up to 32 songs. In Stomp and Hybrid the physical C uses stomp assignment 3, initially Tap Tempo. Older saved assignments are preserved.

The unchanged 492-byte ODP3 prefix carries startup state and the first nine MIDI projections. The legacy 506-byte OGE1 record is retained until an extended slot is written. OGE2 makes the record 596 bytes with 99 copy selectors and a global settings pointer. Slot i owns two 4 KiB sectors at 0x416000 + i × 8192 (zero based). R4 reads R2/R3 OGEF records in place. Full saves use upstream OGP1 with V9 at 256, CTRL at 2304, PMD1 at 2816 and scenes at 3328. A reserved gap contains the GP-180 projection, global settings and integrity metadata. D5-only records are still supported. The inactive copy is verified before publishing a new root. R1 at 0x400000–0x413fff stays read-only. There are two 4 KiB sectors per setlist at 0x4dc000–0x4ebfff with OGS1 records, generation and integrity checks. Earlier firmware cannot read a full R4 save. Test an R3 upgrade with the journal command above, replacing `--e2` with `--r3` and supplying an R3 ELF. See [storage.rs](../opengp150-core/src/performance/rig/storage.rs) for the offsets.

## GP-180 peripherals

[ADC1](src/gp180_input.rs) alternates MASTER and external expression on channels 12 and 8. Jack 1 [selects TRS MIDI IN](src/gp180_midi_in.rs) or EXP. Jack 2 uses the debounced GPIO1 pins 24 and 26. GP-180 uses the external EXP2 assignment and stores jack 2 mode in the unused toe calibration field. E2 through E4 settings with the old jack default become external EXP when loaded. The previous NOR record stays in place until a successful commit.

[Power](src/gp180_power.rs) checks the inherited clock tree and keeps SDRAM and USB clock sources intact. AUTO uses recent audio interrupt peaks to choose 528 or 600 MHz. The PMU uses LPUART5. Both charge settings keep GPIO2[27] low. No overclock or reverse boost is enabled.

Build [gp180-probe](../../scripts/gp180-probe.m) on macOS with the command in its header. The read-only queries below return twelve little-endian words following the D5 packing convention. Word 0 is OGD1. Use `--panel 500 40` for a bounded trace from a single CoreMIDI client. Every line starts with the query number and contains a JSON array. The sequence 41, 35, 43, 25, 45 repeats with a 40 ms interval. Query 35 includes the UI page and active slot. Query 25 includes MASTER, bypass and the DAC peak. Run one diagnostic reader at a time.

| Query | Words 1 through 11 |
| --- | --- |
| 41 | EXP ADC (65535 unavailable), calibrated percent, jack 1/2 + target + output, heel, toe, curve/invert/auto engage/auto save, successful preset saves, settings saves, failures, NOR generation, mapped EXP parameter as float bits |
| 43 | CPU MHz, error/mode/step count, CBCDR, CBCMR, PLL ARM, PMU TX/ACK counts, status/charge mode/flags/readiness, PLL SYS, ISR cycles, late blocks, uptime in ms |
| 45 | USB, BLE and TRS triples of received/applied/last channel message. Last word of each triple is status/data1/data2/applied. Then UART byte count and errors/drops/source with RX enable in bit 7/channel |
| 47 | Bank/letter (zero based), slot (one based) and capacity packed into word 1. CRC32 of saved raw preset, scenes, saved D5 and live D5. Copy selector/full DSP/output/error. Live status. Words 8–11 contain the saved 16-byte name |

## Review map

| Where | Shared behavior and board boundary |
| --- | --- |
| [Core](../opengp150-core/src/lib.rs) | GP-180 opts into `gp180-board`. Upstream defaults remain on GP-150. Device identity, panel events, VTSI validation and filters live in separate modules. |
| [Audio engine](src/gp180_engine.rs) and [DSP](../opengp150-core/src/dsp.rs) | The stock OpenGP150 FwNode owns the 12 slots, models, routing, scenes, tuner and looper. A native insert uses the GP-180 profile library in the SNP slot. The board handles SAI timing, mute and MASTER. The D5 DSP path remains for D5 imports and diagnostics. |
| [LCD](../opengp150-core/src/lcd_ui/gp180.rs) and [controls](../opengp150-core/src/performance/ui.rs) | Reuse the shared renderer and model descriptors. The optional performance profile maps three footswitches, the panel and GP-180 labels. [DMA7](src/gp180_lcd_dma.rs) sends completed rectangles, waits for TE with a timeout and retries at a lower clock on errors. |
| [Startup](src/main.rs) and [memory](link.x) | Reuse clocks, controls UART, eDMA, HAL, IOMUXC, SAI codec and USB1 directly from the GP-150 firmware. Board code supplies reset, MPU, USB identity, cable handling and flash layout. A separate Cargo workspace prevents feature unification with GP-150. |
| [Presets](src/gp180_rig.rs) and [NOR](src/gp180_store.rs) | The loader takes the application at 0x38000. The two-copy journal occupies 0x414000–0x4dbfff. Read-only SnapTone catalog and profiles start at 0x740000. Preset writes reference the profile index. No D5 migration from the old application area. |
| [BLE](../opengp150-core/src/bt_proto/gp180.rs) and [bank exchange](../opengp150-core/src/performance/bank.rs) | The board handles SPI. The core handles fragmented packets, MIDI and ACK sequencing. Local SAVE preserves full scenes. D5 SysEx replaces the addressed slots with D5 records, losing extended parameters and scenes there. |

When adding models, edit the common model descriptors and DSP. For changes to GPIO, timing or power, keep the implementation in this board target. For a shared interface change run both builds. Review the original-file diff separately with `git diff --diff-filter=M 8655e3b0 -- crates`. The GP-180 workflow has read-only repository access and publishes only rendered PNGs.

## What a hardware report should cover

Record BIN hash, board revision if known, cold boot and USB reconnect behavior. With the listening level down, verify mute at MASTER zero, then raise it gradually. Cycle through all modes repeatedly and check for blank frames, offsets and tearing during audio, including after idle. Observe TE, recovery counts, missed audio deadlines and DMA errors. Hold BACK for two seconds to reinitialize the screen if needed. Record any recovery as a fault.

Verify native profiles by ear, two-way USB and BLE MIDI, a test slot saved across power-off and a disposable bank round trip. Suite R5 over USB also supports IR, NAM, trusted User FX and custom LCD layouts. Test MIDI over TRS and battery telemetry separately.

## R5 library storage

The [library adapter](../opengp150-core/src/performance/rig/library.rs) maps slot IDs onto two application gaps, [0x37e000, 0x400000) and [0x4ec000, 0x54c000). The loader application ends at or below 0x37002a. Both the R1–R4 journals and native SnapTone area stay outside this mapping. Each IR and the three combined OGL3 screens use one 4 KiB sector per copy. Each .ogfx has nine sectors per copy and each OPNM has two. The foreground verifies payload pages before publishing a checksummed header. A zero-length payload marks deletion. On boot it chooses the newest intact generation, including tombstones.

Only load trusted plugins. Executable packages use the original OpenGP150 native ARM ABI. The USB library adapter accepts the three asset targets and rejects application updates. Use scripts/gp180.sh check to exercise the actual ARM firmware against synthetic NOR, including interrupted writes and damaged copies.

## Battery monitor

Stock GP-180 firmware 1.1.1 uses ADC1_IN14 for the cell divider, channel index 6 in trigger 0. The [foreground conversion scheduler](src/gp180_input.rs) samples that channel between MASTER and external EXP conversions without using an ADC IRQ. The [monitor](src/gp180_battery.rs) reuses the GP-150 voltage conversion, trimmed mean and state-of-charge tracker. CH641 input and charging-path flags plus GPIO1[11] distinguish charging from power alone. The monitor never changes the charge mode.

The panel and Suite consume the same telemetry. The 16-byte ID `OpenGP180-FW-R51` retains R5 discovery and adds a read-only extended diagnostics reply. Raw ADC value and millivolts are available there. The [ARM test](emulator/battery.py) checks a simulated cell voltage, start-up and missing data via the actual USB response handler. Additional host tests cover USB, DC and unplugging.

## R5.1 desktop package on Apple Silicon

Use a fresh shell at the repository root. The updater is a separate binary behind an opt-in Cargo feature. Build Suite with the default features. The packaging script expects the tested R5.1 BIN, verifies its digest, runs an offline transfer, and never opens a MIDI port.

```sh
export OPENGP150_GIT_HASH=720ac244
export RUSTFLAGS="--remap-path-prefix=$HOME=/home/build --remap-path-prefix=$PWD=."
cargo test --locked --release -p opengp150
cargo test --locked --release -p opengp150 --features gp180-update --bin gp180-update
cargo build --locked --release -p opengp150 --bin gp150-suite
cargo build --locked --release -p opengp150 --features gp180-update --bin gp180-update
scripts/gp180-macos.sh /path/to/OpenGP180-R5.1.bin target/gp180-dist
```

For a different build use the packer's independent check and the digest of that exact file for an offline updater test. Keep each published identity and hash reserved for its release.
