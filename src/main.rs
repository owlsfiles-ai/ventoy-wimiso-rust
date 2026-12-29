//! ventoy-wimiso (Rust edition): build `ventoy_wimboot.img`, the ISO
//! template Ventoy uses to boot a Windows WIM file.  Re-implements
//! `mkwimboot.sh` from ventoy/wimiso with a built-in ISO 9660 +
//! El Torito writer instead of mkisofs, and can inject a real
//! `boot.wim` into the template while building.
//!
//! The template files themselves (BOOTMGR, BCD, boot.sdi,
//! etfsboot.com, bootx64.efi inside efi.img) come directly from a
//! Windows ISO and are NOT open source — upstream's own README says
//! so, and that repository has no licence file.  They are therefore
//! not bundled here: supply a template directory extracted from the
//! upstream ventoy_wimboot release or your own Windows media.

mod iso;

use std::env;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::exit;

const VERSION: &str = "0.1.0";
const REQUIRED: [&str; 7] = [
    "bootmgr",
    "boot/bcd",
    "boot/boot.sdi",
    "boot/boot.wim",
    "boot/etfsboot.com",
    "efi.img",
    "efi/microsoft/boot/bcd",
];

fn usage() -> &'static str {
    "ventoy-wimiso 0.1.0 (Rust edition) — Ventoy WIM boot ISO builder\n\
     \n\
     USAGE:\n\
     \x20 ventoy-wimiso build TEMPLATE_DIR [--wim FILE.wim]\n\
     \x20                     [-o ventoy_wimboot.img] [--force]\n\
     \x20 ventoy-wimiso verify-template TEMPLATE_DIR\n\
     \x20 ventoy-wimiso inspect IMAGE.img\n\
     \x20 ventoy-wimiso --help | --version\n\
     \n\
     TEMPLATE_DIR must contain (from a Windows ISO / upstream release):\n\
     \x20 BOOTMGR, boot/bcd, boot/boot.sdi, boot/boot.wim (placeholder ok),\n\
     \x20 boot/etfsboot.com, efi.img, efi/microsoft/boot/bcd\n\
     --wim replaces boot/boot.wim with a real WIM file (magic checked).\n\
     The result is a BIOS+UEFI El Torito ISO 9660 image; no mkisofs needed.\n"
}

fn err_exit(msg: &str) -> ! {
    eprintln!("error: {msg}");
    exit(1)
}

fn has(entries: &[iso::Entry], rel_lower: &str) -> bool {
    entries
        .iter()
        .any(|e| !e.is_dir() && e.rel.to_ascii_lowercase() == rel_lower)
}

fn prepare(template: &Path, wim: Option<&Path>) -> Result<Vec<iso::Entry>, String> {
    if !template.is_dir() {
        return Err(format!("template {} is not a directory", template.display()));
    }
    let mut entries = iso::collect(template)?;
    // With --wim the placeholder boot/boot.wim may be absent.
    let missing: Vec<&str> = REQUIRED
        .iter()
        .filter(|r| !has(&entries, r) && !(wim.is_some() && **r == "boot/boot.wim"))
        .copied()
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "template {} is missing required file(s): {}",
            template.display(),
            missing.join(", ")
        ));
    }
    if let Some(wim) = wim {
        let mut f = File::open(wim)
            .map_err(|e| format!("cannot open {}: {e}", wim.display()))?;
        let size = f
            .metadata()
            .map_err(|e| format!("cannot stat {}: {e}", wim.display()))?
            .len();
        let mut magic = [0u8; 8];
        f.read_exact(&mut magic)
            .map_err(|e| format!("cannot read {}: {e}", wim.display()))?;
        if &magic != b"MSWIM\0\0\0" {
            return Err(format!(
                "{} does not start with the WIM magic MSWIM; refusing to inject it as boot.wim",
                wim.display()
            ));
        }
        if size > 0xFFFF_FFFF {
            return Err(format!(
                "{} is {size} bytes; ISO 9660 single-extent files must be < 4 GiB",
                wim.display()
            ));
        }
        entries.retain(|e| e.rel.to_ascii_lowercase() != "boot/boot.wim");
        entries.push(iso::Entry {
            rel: "boot/boot.wim".into(),
            size,
            src: iso::Src::File(wim.to_path_buf()),
        });
        entries.sort_by(|a, b| a.rel.cmp(&b.rel));
    }
    for rel in ["boot/etfsboot.com", "efi.img"] {
        let e = entries
            .iter()
            .find(|e| e.rel.to_ascii_lowercase() == rel)
            .unwrap();
        if e.size == 0 || e.size % 512 != 0 {
            return Err(format!(
                "{rel} is {} bytes; expected a non-zero multiple of 512",
                e.size
            ));
        }
    }
    Ok(entries)
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        print!("{}", usage());
        return;
    }
    let result: Result<String, String> = match args[0].as_str() {
        "--help" | "-h" | "help" => {
            print!("{}", usage());
            return;
        }
        "--version" | "-V" => {
            println!("ventoy-wimiso {VERSION} (Rust edition)");
            return;
        }
        "build" => {
            let mut template: Option<PathBuf> = None;
            let mut wim: Option<PathBuf> = None;
            let mut out = PathBuf::from("ventoy_wimboot.img");
            let mut force = false;
            let mut i = 1;
            let mut bad = None;
            while i < args.len() {
                match args[i].as_str() {
                    "-o" | "--output" => {
                        i += 1;
                        if i < args.len() {
                            out = PathBuf::from(&args[i]);
                        } else {
                            bad = Some("missing value for -o".to_string());
                        }
                    }
                    "--wim" => {
                        i += 1;
                        if i < args.len() {
                            wim = Some(PathBuf::from(&args[i]));
                        } else {
                            bad = Some("missing value for --wim".to_string());
                        }
                    }
                    "--force" | "-f" => force = true,
                    other if !other.starts_with('-') && template.is_none() => {
                        template = Some(PathBuf::from(other))
                    }
                    other => bad = Some(format!("unexpected argument: {other}")),
                }
                i += 1;
            }
            match (bad, template) {
                (Some(e), _) => Err(e),
                (None, None) => Err("usage: ventoy-wimiso build TEMPLATE_DIR [--wim FILE.wim] [-o OUT]".into()),
                (None, Some(t)) => {
                    if out.exists() && !force {
                        Err(format!("{} already exists (use --force)", out.display()))
                    } else {
                        prepare(&t, wim.as_deref()).and_then(|entries| {
                            iso::build(&entries, "VENTOY_WIMBOOT", &out)
                        })
                    }
                }
            }
        }
        "verify-template" if args.len() == 2 => {
            prepare(Path::new(&args[1]), None).map(|entries| {
                format!(
                    "OK: template {} has all required files ({} entries)",
                    args[1],
                    entries.len()
                )
            })
        }
        "inspect" if args.len() == 2 => iso::inspect(Path::new(&args[1])),
        other => Err(format!("unknown command: {other}\n\n{}", usage())),
    };
    match result {
        Ok(s) => {
            print!("{s}");
            if !s.ends_with('\n') {
                println!();
            }
        }
        Err(e) => err_exit(&e),
    }
}
