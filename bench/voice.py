"""Synthetic speech/noise regression against the packaged Windows binary."""
from pathlib import Path
import array
import math
import random
import subprocess
import tempfile
import wave

app = Path("Iridium voice decoder.exe").resolve()
rng = random.Random(42)


def noise(n, peak):
    return [rng.randint(-peak, peak) for _ in range(n)]


def rms(data):
    return math.sqrt(sum(x * x for x in data) / len(data))


def process(folder, name, data):
    path = folder / (name + ".wav")
    with wave.open(str(path), "wb") as w:
        w.setparams((1, 2, 8000, 0, "NONE", "NONE"))
        w.writeframes(array.array("h", data).tobytes())
    subprocess.run([app, "--process-wav", path, "voice"], check=True, timeout=30)
    with wave.open(str(folder / (name + "-voice-001.wav")), "rb") as r:
        assert r.getparams()[:4] == (1, 2, 8000, len(data))
        return array.array("h", r.readframes(len(data)))


with tempfile.TemporaryDirectory() as tmp:
    folder = Path(tmp)
    issues = []
    background = noise(32_000, 2100)
    clicks = background.copy()
    clicks[8000] = 32000
    clicks[18000] = -32000
    hum = [round(1800 * math.sin(2 * math.pi * 50 * i / 8000)) for i in range(32000)]
    tone = [round(900 * math.sin(2 * math.pi * 1000 * i / 8000)) for i in range(32000)]
    for name, data in [
        ("noise", background), ("clicks", clicks), ("hum", hum), ("tone", tone),
        ("tone_partial", tone[:-17]), ("tone_bursts", (tone[:3221] + [0] * 1200) * 7),
    ]:
        out = process(folder, name, data)
        print(name, "input RMS", round(rms(data), 2), "output RMS", round(rms(out), 2),
              "nonzero", sum(s != 0 for s in out), flush=True)
        if any(out): issues.append(name)

    with wave.open("speech-fixture.wav", "rb") as r:
        assert r.getparams()[:3] == (1, 2, 8000)
        clean = array.array("h", r.readframes(r.getnframes()))
    assert len(clean) > 16000 and rms(clean) > 30
    for peak in (0, 350):
        n = len(clean)
        src = noise(16000, 350) + [
            max(-32768, min(32767, x+y)) for x, y in zip(clean, noise(n, peak))
        ] + noise(16000, 350)
        out = process(folder, f"speech{peak}", src)
        inside = out[16000:-16000]
        pause = out[:12000] + out[-12000:]
        active = [i for i in range(0, n-79, 80) if rms(clean[i:i+80]) > 200]
        kept = sum(rms(inside[i:i+80]) > 25 for i in active) / max(1, len(active))
        print("speech noise peak", peak, "active frames kept", round(kept, 3),
              "speech RMS", round(rms(inside), 2), "pause RMS", round(rms(pause), 2), flush=True)
        if rms(inside) <= 50 or kept <= 0.60: issues.append(f"Speech gate too aggressive for {peak}")
        if any(pause): issues.append(f"Background leaked into quiet sections {peak}")
    assert not issues, issues
