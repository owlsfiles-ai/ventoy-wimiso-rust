# ventoy-wimiso (Rust edition)

Build `ventoy_wimboot.img`, the ISO template Ventoy uses to boot a
Windows **WIM** file.

This re-implements upstream `mkwimboot.sh` with a built-in
ISO 9660 + El Torito writer instead of `mkisofs`, producing a
BIOS+UEFI bootable image, and can inject a real `boot.wim` while
building.

This is the **Rust edition**; a functionally identical
blood edition lives in
[ventoy-wimiso-blood](https://github.com/owlsfiles-ai/ventoy-wimiso-blood).
Upstream project: https://github.com/ventoy/wimiso

## Usage

```sh
ventoy-wimiso verify-template wimiso/
ventoy-wimiso build wimiso/ -o ventoy_wimboot.img
ventoy-wimiso build wimiso/ --wim boot.wim -o ventoy_wimboot.img
ventoy-wimiso inspect ventoy_wimboot.img
```

## Notes and honest limits

- **Template files are not bundled.** As upstream's own README
  states, `BOOTMGR`, `bcd`, `boot.sdi`, `etfsboot.com` and
  `bootx64.efi` come directly from a Windows ISO and are **not open
  source** (that repository has no licence file). This repository
  therefore ships only the builder. Supply a template directory
  extracted from the upstream `ventoy_wimboot` release or your own
  Windows media containing `BOOTMGR`, `boot/bcd`, `boot/boot.sdi`,
  `boot/boot.wim` (placeholder ok), `boot/etfsboot.com`, `efi.img`,
  `efi/microsoft/boot/bcd`.
- `--wim` checks the `MSWIM` magic before injecting.
- ISO names are plain ISO 9660 (upper-case, `;1` suffix, ≤31 chars),
  no Rock Ridge/Joliet — the classic Windows-install-ISO layout that
  BOOTMGR and UEFI firmware read. Files must be < 4 GiB.
- Bootability was verified structurally (PVD, both path tables,
  El Torito catalog checksums, boot entries pointing at the right
  extents), not by booting real Windows media.

Upstream issues found during this rewrite were reported at https://github.com/ventoy/wimiso/issues/9

## Build

```sh
cargo build --release
./target/release/ventoy-wimiso --help
cargo test --release
```
No external crates: the binary is self-contained (system tools noted
below are invoked only where upstream also needed them).

## Licence

GPL-3.0-or-later. Adapted from the upstream Ventoy project named
above (GPL-3.0 where upstream states one); not affiliated with or
endorsed by the Ventoy project. Windows-derived template binaries,
where relevant, are not included and remain their owners' property.
