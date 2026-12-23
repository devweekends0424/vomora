"""VM-024: inspect macOS say's pitch and duration without playing sound."""
import array
import json
import math
import pathlib
import platform
import re
import statistics
import subprocess
import sys
import tempfile
import wave

def pcm16(path):
    with wave.open(str(path), "rb") as inf:
        rate, frames = inf.getframerate(), inf.getnframes()
        if inf.getsampwidth() != 2 or inf.getnchannels() != 1 or inf.getcomptype() != "NONE":
            raise ValueError("expected mono signed 16-bit PCM")
        data = array.array('h', inf.readframes(frames))
    if sys.byteorder != "little":
        data.byteswap()
    return rate, data

def voiced_f0(samples, rate):
    step = max(1, rate // 8000)
    low_rate = rate / step
    # Low-pass the decimation by averaging each group of consecutive samples.
    signal = [sum(samples[i:i+step]) / step / 32768 for i in range(0, len(samples)-step+1, step)]
    width, hop = round(low_rate * 0.044), round(low_rate * 0.022)
    min_lag, max_lag = math.ceil(low_rate / 430), math.floor(low_rate / 75)
    estimates = []
    for i in range(0, len(signal)-width, hop):
        window = signal[i:i+width]
        mean = statistics.mean(window)
        window = [x-mean for x in window]
        if math.sqrt(sum(x*x for x in window)/len(window)) < 0.02:
            continue
        corr = []
        for lag in range(min_lag-1, max_lag+2):
            left, right = window[:-lag], window[lag:]
            denom = math.sqrt(sum(x*x for x in left)*sum(x*x for x in right))
            corr.append(sum(a*b for a,b in zip(left, right))/denom if denom else 0)
        peaks = [j for j in range(1,len(corr)-1) if corr[j] >= corr[j-1] and corr[j] > corr[j+1]]
        best = max((corr[j] for j in peaks), default=0)
        if best < 0.72:
            continue
        # First near-best autocorrelation peak avoids picking harmonics of period.
        j = next(j for j in peaks if corr[j] >= max(0.72, best * 0.91))
        estimates.append(low_rate / (min_lag - 1 + j))
    if len(estimates) < 15:
        raise ValueError("too few confidently voiced frames")
    return statistics.median(estimates), len(estimates)

FIXTURE = "今日は青い空を見ています。"
PITCHES = (40, 46, 52)
VOICE = "Kyoko"
SPEAKING_RATE = 180
SAMPLE_RATE = 24000


def probe():
    if platform.system() != "Darwin":
        raise ValueError("requires macOS")
    voices = subprocess.run(
        ["/usr/bin/say", "-v", "?"], check=True, capture_output=True, text=True, timeout=20,
    )
    if not any(
        re.match(r"^Kyoko(?:\s|$)", line) and "ja_JP" in line.split()
        for line in (voices.stdout + "\n" + voices.stderr).splitlines()
    ):
        raise ValueError("requires the installed Japanese Kyoko voice")
    results = []
    with tempfile.TemporaryDirectory(prefix="vomora-pitch-check-") as directory:
        folder = pathlib.Path(directory)
        for pitch in PITCHES:
            aiff, wav = folder / f"{pitch}.aiff", folder / f"{pitch}.wav"
            subprocess.run(
                ["/usr/bin/say", "-v", VOICE, "-r", str(SPEAKING_RATE), "-o", str(aiff),
                 f"[[pbas {pitch}]]{FIXTURE}"],
                check=True, capture_output=True, text=True, timeout=30,
            )
            subprocess.run(
                ["/usr/bin/afconvert", "-f", "WAVE", "-d", f"LEI16@{SAMPLE_RATE}", str(aiff), str(wav)],
                check=True, capture_output=True, text=True, timeout=20,
            )
            rate, samples = pcm16(wav)
            if rate != SAMPLE_RATE or not samples or len(samples) > rate * 10:
                raise ValueError("invalid duration or sample rate")
            pitch_hz, voiced = voiced_f0(samples, rate)
            results.append({
                "pitch_base_setting": pitch, "median_f0_hz": round(pitch_hz, 2),
                "voiced_frames": voiced, "duration_ms": round(len(samples) / rate * 1000, 2),
            })
    durations = [row["duration_ms"] for row in results]
    low, center, high = (row["median_f0_hz"] for row in results)
    # Margins catch settings that were ignored while allowing engine jitter.
    directions_ok = low * 1.03 < center and center * 1.03 < high
    duration_ok = max(durations) - min(durations) <= max(40, statistics.median(durations) * 0.03)
    passed = directions_ok and duration_ok
    print(json.dumps({
        "voice": VOICE, "rate_wpm": SPEAKING_RATE, "sample_rate_hz": SAMPLE_RATE,
        "playback": False, "output_device_opened": False, "pitch_direction_ok": directions_ok,
        "duration_ok": duration_ok, "passed": passed, "measurements": results,
    }, ensure_ascii=False, indent=2))
    return 0 if passed else 1


if __name__ == "__main__":
    try:
        sys.exit(probe())
    except (OSError, subprocess.SubprocessError, ValueError, wave.Error) as error:
        print(f"Pitch probe unavailable: {error}", file=sys.stderr)
        sys.exit(2)
