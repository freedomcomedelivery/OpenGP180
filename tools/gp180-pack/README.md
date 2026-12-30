# GP-180 offline packer

Run from the repository root with a recent stable Rust toolchain. The separate Cargo workspace uses the local core crate and shares the upstream HTFW parser and LZO codec. It has no device access.

```sh
cargo test --manifest-path tools/gp180-pack/Cargo.toml --locked --offline
cargo build --manifest-path tools/gp180-pack/Cargo.toml --release --locked --offline
PACK=tools/gp180-pack/target/release/gp180-pack
ELF=crates/opengp180-fw/target/thumbv7em-none-eabihf/release/opengp180-fw
"$PACK" --check-elf "$ELF"
"$PACK" --app "$ELF" tools/gp180-pack/target/gp180-app.raw
```

Both commands work without factory firmware. `--check-elf` validates the ELF and builds the application in memory. `--app` writes the same uncompressed region for emulation. Byte zero corresponds to flash offset `0x38000`. The 40-byte descriptor precedes ITCM, the 12-byte `S2C1` startup record, SDRAM including initialized data, and two zero bytes.

E2 retains the `OpenGP180-StageE1-ITCM` boot ABI. The checks enforce that ABI, the binary GP-180 model marker, vectors, stack reserve and linker memory map. They cannot distinguish releases sharing the ABI or authenticate code.

## HTFW output

Supply your own unmodified GP-180 factory V1.1.1 file. Its required SHA-256 is `e6512040f1a3b7c61a9bbdb32e39adc0dd504c0ea8804ad145a775304653060a`. Keep this file outside the repository.

```sh
STOCK=/path/to/GP-180.bin
"$PACK" "$STOCK" "$ELF" OpenGP180.bin
"$PACK" --check "$STOCK" "$ELF" OpenGP180.bin
```

Only the factory header and first directory entry serve as a template. The generated HTFW contains a single `0x62` application region. The packer decodes it and checks the CRCs and raw bytes before writing. Existing outputs must match byte for byte. `--check` only reads files. To exercise factory verification in the test suite, set `OPENGP_STOCK_DIR` to a directory containing `GP-180.bin`.
