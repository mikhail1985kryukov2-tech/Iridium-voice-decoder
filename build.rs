#[path = "src/brand.rs"]
mod brand;
use std::{env, fs, path::PathBuf, process::Command};

fn icon() -> Vec<u8> {
    // One 64x64 32-bit Windows DIB, followed by its one-bit AND mask.
    let mut bytes = vec![0, 0, 1, 0, 1, 0, 64, 64, 0, 0, 1, 0, 32, 0];
    let size = 40u32 + 64 * 64 * 4 + 64 * 8;
    bytes.extend(size.to_le_bytes());
    bytes.extend(22u32.to_le_bytes());
    for x in [40u32, 64, 128, 0x00200001, 0, 64 * 64 * 4, 0, 0, 0, 0] {
        bytes.extend(x.to_le_bytes());
    }
    let pixels = brand::pixels();
    for row in pixels.as_chunks::<256>().0.iter().rev() {
        for &[r, g, b, a] in row.as_chunks::<4>().0 {
            bytes.extend([b, g, r, a]);
        }
    }
    bytes.resize(22 + size as usize, 0);
    bytes
}

fn main() {
    println!("cargo:rerun-if-changed=src/brand.rs");
    println!("cargo:rerun-if-changed=app.rc");
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    let dir = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    fs::write(dir.join("app.ico"), icon()).unwrap();
    fs::copy("app.rc", dir.join("app.rc")).unwrap();
    let mut candidates = vec![PathBuf::from("rc.exe")];
    if let Some(p) = env::var_os("ProgramFiles(x86)") {
        let sdk = PathBuf::from(p).join("Windows Kits/10/bin");
        let mut tools: Vec<_> = fs::read_dir(sdk)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|x| x.path().join("x64/rc.exe"))
            .filter(|p| p.is_file())
            .collect();
        tools.sort();
        candidates.extend(tools.into_iter().rev());
    }
    for rc in candidates {
        if Command::new(rc)
            .args(["/nologo", "/fo", "app.res", "app.rc"])
            .current_dir(&dir)
            .status()
            .is_ok_and(|s| s.success())
        {
            println!(
                "cargo:rustc-link-arg-bins={}",
                dir.join("app.res").display()
            );
            return;
        }
    }
    println!("cargo:warning=Windows SDK rc.exe not found. Explorer icon omitted.");
}
