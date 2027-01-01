"""Compare trusted 0.1.5 and 0.2.2 source checkouts on the same Windows runner.

python bench/compare.py --baseline ../baseline --candidate . --output benchmark.json

Only temporary copies are modified. No device, samples, codec DLL or Python
packages required. Uses the same local Rust toolchain for both release builds.
"""
import argparse
import json
import os
from pathlib import Path
import platform
import re
import shutil
import statistics
import subprocess
import tempfile


HERE = Path(__file__).resolve().parent
SHARED = {"iq_1s", "spectrum_1s", "pcm_10s"}


def build(source, root, label, version):
    dest = root / label
    dest.mkdir()
    for name in ("Cargo.toml", "Cargo.lock", "app.rc", "build.rs"):
        shutil.copyfile(source / name, dest / name)
    if not re.search(
        r'(?m)^version\s*=\s*"' + re.escape(version) + r'"\s*$',
        (dest / "Cargo.toml").read_text(encoding="utf-8"),
    ):
        raise ValueError(f"{label} must be version {version}")
    shutil.copytree(source / "src", dest / "src")
    for name in ("assets", "data", "resources"):
        if (source / name).is_dir():
            shutil.copytree(source / name, dest / name)
    main = dest / "src" / "main.rs"
    code = main.read_text(encoding="utf-8")
    code = re.sub(r"(?m)^#!\[cfg_attr\(.*windows_subsystem.*\]\s*$", "", code)
    if code.count("fn main() {") != 1:
        raise RuntimeError(f"Unknown Rust entry point in {label}")
    code = code.replace("fn main() {", "fn app_main() {")
    main.write_text(code + "\nmod workload;\nfn main() { workload::run(); }\n", encoding="utf-8")
    shutil.copyfile(HERE / "workload.rs", dest / "src" / "workload.rs")
    with (dest / "src" / "voice.rs").open("a", encoding="utf-8") as file:
        file.write("""
pub(crate) fn bench_finish(x: &[f32]) -> Vec<i16> {
    let mut out = Vec::with_capacity(x.len());
    finish_run(&mut x.to_vec(), &mut out);
    out
}
""")
    target = Path(os.environ["RDV_BENCH_TARGET"]).resolve() if os.environ.get("RDV_BENCH_TARGET") else root / "target"
    flags = ["--cfg", "bench_candidate"] if label == "candidate" else []
    subprocess.run(
        ["cargo", "rustc", "--release", "--locked", "--target-dir", str(target),
         "--bin", "iridium-voice-decoder", "--", "-A", "warnings", *flags],
        cwd=dest,
        check=True,
    )
    exe = dest / "run.exe"
    if triple := os.environ.get("CARGO_BUILD_TARGET"):
        target = target / triple
    shutil.copy2(target / "release" / "iridium-voice-decoder.exe", exe)
    return exe


def summarize(samples):
    result = {}
    for metric in sorted(samples[0]["candidate"]):
        labels = ["baseline", "candidate"] if metric in SHARED else ["candidate"]
        row = {}
        for label in labels:
            values = [round_[label][metric]["ms"] for round_ in samples]
            row[label + "_ms"] = round(statistics.median(values), 5)
        if metric in SHARED:
            digests = {pair[label][metric]["digest"] for pair in samples for label in labels}
            if len(digests) != 1:
                raise RuntimeError(f"Output mismatch in {metric}. Timings are not comparable.")
            row["equal_output"] = True
            row["time_change_pct"] = round(100 * (row["candidate_ms"] / row["baseline_ms"] - 1), 2)
        result[metric] = row
    if not SHARED.issubset(result):
        raise RuntimeError("Missing shared workloads")
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, default=HERE.parent)
    parser.add_argument("--output", type=Path, default=Path("benchmark.json"))
    parser.add_argument("--rounds", type=int, default=8)
    args = parser.parse_args()
    if args.rounds < 2:
        parser.error("Use two or more alternating rounds")
    if os.name != "nt":
        parser.error("Requires Windows x64, MSVC and Rust")
    with tempfile.TemporaryDirectory(prefix="rdvbench-") as temp:
        root = Path(temp)
        apps = {
            "baseline": build(args.baseline.resolve(), root, "baseline", "0.1.5"),
            "candidate": build(args.candidate.resolve(), root, "candidate", "0.2.2"),
        }
        pairs = []
        for n in range(args.rounds):
            pair = {}
            for label in (reversed(apps) if n % 2 else apps):
                out = subprocess.check_output([str(apps[label])], cwd=root, timeout=180)
                pair[label] = json.loads(out)
            pairs.append(pair)
    summary = summarize(pairs)
    print(json.dumps(summary, indent=2))
    result = {
        "baseline": "0.1.5", "candidate": "0.2.2",
        "os": platform.platform(), "cpu": platform.processor(),
        "compiler": subprocess.check_output(["rustc", "-V"], text=True).strip(),
        "method": "Median elapsed ms per workload, one warmup, alternating process order. "
                  "Negative time_change_pct is faster. IQ: 1 s at 8 MS/s, noise and "
                  "unmodulated bursts. PCM: 10 s at 8 kHz, synthetic noise with clicks. "
                  "Speech and Noise are new profiles timed on the first 2 s. "
                  "Excludes radio, codec, file I/O and GUI. Does not assess voice quality.",
        "summary": summary, "raw": pairs,
    }
    args.output.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    if path := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(path, "a", encoding="utf-8") as file:
            print("### Synthetic release benchmarks\n", result["method"], "\n", file=file)
            print("|Workload|0.1.5 ms|0.2.2 ms|Time change|\n|---|---:|---:|---:|", file=file)
            for name, row in summary.items():
                delta = f"{row['time_change_pct']:+.2f}%" if name in SHARED else "New"
                print(f"|{name}|{row.get('baseline_ms', '-')}|{row['candidate_ms']}|{delta}|", file=file)


if __name__ == "__main__":
    main()
