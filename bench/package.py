"""Stage the tested binary, local license notices and benchmark report."""
from pathlib import Path
import json
import hashlib
import subprocess
import zipfile


def stage():
    base = Path("dist")
    base.mkdir(exist_ok=True)
    name = "Iridium-voice-decoder-v0.2.1-live.2-windows-x64.zip"
    target = base / name
    meta = json.loads(subprocess.check_output([
        "cargo", "metadata", "--locked", "--format-version", "1",
        "--filter-platform", "x86_64-pc-windows-msvc"
    ]))
    notices = []
    with zipfile.ZipFile(target, "w", zipfile.ZIP_DEFLATED, compresslevel=9, strict_timestamps=False) as z:
        for path in ("Iridium voice decoder.exe", "README.md", "LICENSE",
                     "DATA-LICENSES.txt", "benchmark.json", "docs/0.2.0.md"):
            z.write(path)
        for path in sorted(Path("docs").glob("*")):
            if path.name != "0.2.0.md" and path.suffix in {".png", ".md"}:
                z.write(path)
        for pkg in meta["packages"]:
            if not pkg["source"]:
                continue
            label = f"{pkg['name']}-{pkg['version']}"
            notices.append(f"{label}    {pkg['license'] or 'see package'}    "
                           f"https://crates.io/crates/{pkg['name']}/{pkg['version']}")
            root = Path(pkg["manifest_path"]).parent
            for file in sorted(root.rglob("*")):
                if file.is_file() and file.name.lower().startswith(("license", "licence", "copyright", "notice", "copying")):
                    z.write(file, f"licenses/{label}/{file.relative_to(root).as_posix()}")
        z.writestr("THIRD-PARTY-NOTICES.txt", "\n".join(sorted(notices)) + "\n")
        exe_hash = hashlib.sha256(Path("Iridium voice decoder.exe").read_bytes()).hexdigest().upper()
        z.writestr("SHA256.txt", f"{exe_hash}  Iridium voice decoder.exe\r\n")
    with zipfile.ZipFile(target) as z:
        assert z.testzip() is None
        assert any(p.startswith("licenses/nnnoiseless-") for p in z.namelist())
        assert z.read("Iridium voice decoder.exe")[:2] == b"MZ"
    checksum = hashlib.sha256(target.read_bytes()).hexdigest()
    (base / (name + ".sha256")).write_bytes(f"{checksum}  {name}\n".encode("ascii"))
    print(f"Verified {name} {target.stat().st_size} bytes SHA256={checksum}")


if __name__ == "__main__":
    stage()
