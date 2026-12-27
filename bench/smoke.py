"""Black-box WAV regression using synthetic non-musical input."""
from pathlib import Path
import tempfile
import wave
import array
import subprocess
import random

app = Path("Iridium voice decoder.exe").resolve()
with tempfile.TemporaryDirectory() as tmp:
    path = Path(tmp) / "Проверка 8 кГц.wav"
    rng = random.Random(42)
    noise = [rng.randint(-1600, 1600) for _ in range(6333)]
    noise[333] = 32767
    source = array.array("h", noise + [0] * 720 + noise)
    with wave.open(str(path), "wb") as w:
        w.setparams((1, 2, 8000, 0, "NONE", "NONE"))
        w.writeframes(source.tobytes())
    before = path.read_bytes()
    for profile, suffix in (("speech", "speech-001"), ("noise", "rnnoise-001"), ("speech", "speech-002")):
        subprocess.run([app, "--process-wav", path, profile], check=True, timeout=30)
        assert before == path.read_bytes()
        with wave.open(str(path.with_name(f"{path.stem}-{suffix}.wav")), "rb") as r:
            assert r.getparams()[:4] == (1, 2, 8000, len(source))
            pcm = array.array("h", r.readframes(len(source)))
            assert max(map(abs, pcm)) <= 29200
            assert not any(pcm[6333:7053])
            assert pcm[:6333] == pcm[7053:]
            assert any(pcm) and pcm != source
    print("Release EXE: Speech / RNNoise / gap / duration / original / unique paths OK")
