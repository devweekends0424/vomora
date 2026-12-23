"""VM-033: benchmark the real offline WAV workflow without real input/output devices."""

import hashlib
import json
import math
import pathlib
import struct
import subprocess
import tempfile
import wave

RATE = 48_000
FRAMES = RATE * 3
CARRIER_HZ = 220
PRESETS = {"natural": 0, "bright": 3, "deep": -3}


def write_fixture(path):
    values = []
    for index in range(FRAMES):
        t = index / RATE
        # A 1 s controlled tone is followed by a voiced-like harmonic envelope.
        if t < 1.5:
            level = 0.28 * min(1.0, 15 * t, 40 * (1.5 - t))
            sample = level * math.sin(math.tau * CARRIER_HZ * t)
        else:
            level = 0.59 * max(0.0, math.cos(math.tau * 3 * (t - 1.5)))
            sample = level * sum(
                gain * math.sin(math.tau * CARRIER_HZ * harmonic * t)
                for harmonic, gain in [(1, 0.68), (2, 0.23), (3, 0.09)]
            )
        values.append(round(sample * 32767))
    with wave.open(str(path), "wb") as out:
        out.setparams((1, 2, RATE, 0, "NONE", "not compressed"))
        out.writeframes(struct.pack(f"<{len(values)}h", *values))
    return values


def read_fixture(path):
    with wave.open(str(path), "rb") as inp:
        if (inp.getnchannels(), inp.getsampwidth(), inp.getframerate(), inp.getnframes()) != (1, 2, RATE, FRAMES):
            raise ValueError("output changed PCM format or length")
        return struct.unpack(f"<{FRAMES}h", inp.readframes(FRAMES))


def dominant_tone_and_residual(samples):
    # The pure tone is measured over a settled segment, fitting sine + cosine.
    downsample = 6
    rate = RATE / downsample
    signal = [sample / 32768 for sample in samples[RATE * 2 // 5:RATE * 7 // 5:downsample]]
    total = sum(sample**2 for sample in signal)
    if total <= 0:
        raise ValueError("silent output")
    bins = []
    for freq in range(120, 340):
        step = math.tau * freq / rate
        real = sum(sample * math.cos(step * i) for i, sample in enumerate(signal))
        imag = sum(sample * math.sin(step * i) for i, sample in enumerate(signal))
        bins.append((freq, real**2 + imag**2))
    dominant, power = max(bins, key=lambda item: item[1])
    residual = max(0.0, 1.0 - (2 * power / len(signal)) / total)
    return dominant, residual


def main():
    rust = pathlib.Path(__file__).resolve().with_name("voice_effects_fixture.rs")
    with tempfile.TemporaryDirectory(prefix="vomora-voice-fixture-") as scratch:
        folder = pathlib.Path(scratch)
        program = folder / "check"
        subprocess.run(["rustc", "--edition=2024", "-O", rust, "-o", program], check=True, timeout=45)
        original = folder / "unprocessed.wav"
        expected = write_fixture(original)
        digest = hashlib.sha256(original.read_bytes()).digest()
        measurements = []
        for preset, pitch in PRESETS.items():
            output = folder / f"{preset}.wav"
            completed = subprocess.run(
                [program, preset, original, output], text=True, check=True,
                capture_output=True, timeout=15,
            )
            elapsed_us = int(next(line.split("=", 1)[1] for line in completed.stdout.splitlines()
                                  if line.startswith("elapsed_us=")))
            if "playback=false" not in completed.stdout:
                raise ValueError("offline conversion did not report playback=false")
            decoded = read_fixture(output)
            if hashlib.sha256(original.read_bytes()).digest() != digest:
                raise ValueError("original fixture was modified")
            clip_count = sum(sample in (-32768, 32767) for sample in decoded)
            tone, residual = dominant_tone_and_residual(decoded)
            target = CARRIER_HZ * 2**(pitch / 12)
            if clip_count or abs(tone - target) > 15 or (preset == "natural" and list(decoded) != expected):
                raise ValueError(f"{preset}: clip, format, pass-through, or pitch check failed")
            measurements.append({
                "preset": preset, "wall_ms_conversion_including_file_io": round(elapsed_us / 1000, 3),
                "dominant_hz": tone, "residual_energy_fraction_vs_best_single_tone": round(residual, 5),
                "clip_samples": clip_count, "frames": len(decoded),
            })
    print(json.dumps({"sample_rate_hz": RATE, "playback": False, "capture": False,
                      "measurements": measurements}, indent=2))


if __name__ == "__main__":
    main()
