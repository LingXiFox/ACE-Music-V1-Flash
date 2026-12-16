"""Initial high-frication reconstruction on 48 kHz stereo PCM."""

from dataclasses import dataclass

import numpy as np

from .audio_output import RATE

WINDOW = RATE // 20
STEP = RATE // 100


@dataclass(frozen=True)
class Consonant:
    center: int
    duration: int
    level_db: float
    short: bool = False


def _db(power):
    return 10 * np.log10(np.maximum(power, 1e-20))


def _features(audio):
    """Measure mid/side power in bounded batches. Each column is one 10 ms step."""
    win = np.hanning(WINDOW)
    scale = 2 / (WINDOW * (win @ win))
    frames = np.lib.stride_tricks.sliding_window_view(audio, WINDOW, axis=0)[::STEP]
    for start in range(0, len(frames), 96):
        spectrum = np.fft.rfft(frames[start : start + 96] * win, axis=2)
        mid = np.abs(spectrum.mean(axis=1)) ** 2 * scale
        # 20 Hz per bin. Reject wide stereo cymbals, resolved notes and voiced harmonics.
        band = mid[:, 255:780]
        high = band.sum(axis=1)
        side = np.abs(spectrum[:, 0, 255:780] - spectrum[:, 1, 255:780]) ** 2 * (scale / 4)
        yield np.column_stack(
            (
                _db(high),
                _db(mid[:, 50:255].sum(axis=1)),
                _db(side.sum(axis=1)),
                _db(band.max(axis=1)),
                (band @ np.arange(255, 780)) * 20 / np.maximum(high, 1e-20),
                _db(mid[:, 10:60].sum(axis=1)),
            )
        )


def detect(audio):
    """Return isolated fricatives bracketed by stronger low-mid vocal energy."""
    if len(audio) < RATE:
        return []
    high, speech, side, tone, centroid, voice = np.concatenate(list(_features(audio))).T
    active = (
        (high > -35)
        & (high - speech > 7)
        & (side - high < -18)
        & (tone - high < -10)
        & (centroid > 6800)
        & (centroid < 10300)
    )
    # Join up to two weak frames, without merging separate syllables.
    indices = np.flatnonzero(active)
    found = []
    for group in np.split(indices, np.flatnonzero(np.diff(indices) > 3) + 1):
        # Leave ordinary short attacks alone. Require at least 150 ms of evidence.
        if len(group) < 15:
            continue
        first, last = int(group[0]), int(group[-1])
        length = last - first + 1
        if length > 30 or len(group) < 0.8 * length or first < 65 or last + 22 >= len(high):
            continue
        if high[group].max() < -25 or np.median(high[group]) < -29:
            continue
        before = voice[first - 16 : first].max()
        after = voice[last + 1 : last + 17].max()
        if min(before, after) < max(-32, np.median(voice[group]) + 4):
            continue
        if max(high[first - 10 : first].min(), high[last + 1 : last + 11].min()) > -38:
            continue
        center = (first + last) * STEP // 2 + WINDOW // 2 + STEP
        if found and center - found[-1].center < RATE // 2:
            continue
        # Anchor the new sound to nearby vowels, never to the level of the artifact.
        level = float(np.clip((before + after) / 2 - 18, -39, -31))
        found.append(Consonant(center, length * STEP, level))
    # Short consonants need their own timing. Preserve the long detector's decisions.
    active = (
        (high > -35)
        & (high - speech > 5)
        & (side - high < -16)
        & (tone - high < -9)
        & (centroid > 6500)
        & (centroid < 11200)
    )
    # In denser mixes require a higher absolute peak and lower tonal concentration.
    dense = (
        (high > -31)
        & (high - speech > -0.5)
        & (side - high < -13)
        & (tone - high < -10)
        & (centroid > 6100)
        & (centroid < 11100)
    )
    for mask, dense_mix in [(active, False), (dense, True)]:
        indices = np.flatnonzero(mask)
        for group in np.split(indices, np.flatnonzero(np.diff(indices) > 2) + 1):
            if len(group) < (4 if dense_mix else 3):
                continue
            first, last = int(group[0]), int(group[-1])
            length = last - first + 1
            if length > (20 if dense_mix else 16) or len(group) < 0.8 * length or first < 20 or last + 20 >= len(high):
                continue
            peak = high[group].max()
            threshold = -20 if dense_mix or length < 9 else -24
            if peak < threshold or np.median(high[group] - speech[group]) < (2 if dense_mix else 8):
                continue
            before = voice[first - 18 : first].max()
            after = voice[last + 1 : last + 19].max()
            if min(before, after) < -34 or max(before, after) < -25:
                continue
            if min(peak - high[first - 10 : first].min(), peak - high[last + 1 : last + 11].min()) < 10:
                continue
            center = (first + last) * STEP // 2 + WINDOW // 2
            duration = length * STEP
            if any(
                abs(center - q.center) < (duration + q.duration) // 2 + int((0.08 if q.short else 0.115) * RATE)
                for q in found
            ):
                continue
            level = float(np.clip((before + after) / 2 - 16, -36, -29))
            found.append(Consonant(center, duration, level, short=True))
    return sorted(found, key=lambda event: event.center)


def _ramp(x):
    return 0.5 - 0.5 * np.cos(np.pi * np.clip(x, 0, 1))


def _patch(audio, event):
    """Rebuild only excess upper frication, leaving the original spectral shoulders intact."""
    size, hop = RATE // 50, RATE // 400
    half = event.duration // 2 + 4 * STEP
    start = event.center - half
    segment = audio[start - size : start + 2 * half + size]
    mid = segment.mean(axis=1, dtype=np.float64)
    win = np.hanning(size + 1)[:-1]
    positions = np.arange(0, len(mid) - size + 1, hop)

    def spectrum(x):
        return np.fft.rfft(np.lib.stride_tricks.sliding_window_view(x, size)[::hop] * win)

    z = spectrum(mid)
    hz = np.fft.rfftfreq(size, 1 / RATE)
    power = 2 * abs(z) ** 2 / (size * (win @ win))

    def band(lo, hi):
        return power[:, (hz >= lo) & (hz < hi)].sum(1)

    lower = band(4600, 7000)
    upper = band(7300, 14500)
    # A consonant with a low spectral center needs more of its upper shoulder to
    # distinguish it from an /s/. Estimate this per syllable, not per FFT frame.
    inside = np.abs(positions + size // 2 - len(mid) // 2) <= event.duration // 2
    tilt = _db(lower[inside].sum()) - _db(upper[inside].sum())
    protect = _ramp((tilt + 9) / 15)
    low = 6000 + 1300 * protect
    mask = _ramp((hz - low) / 1400) * _ramp((19000 - hz) / 4000)
    # Keep the original amplitude modulation, including plosive onsets. A short
    # smooth trajectory drives a new texture around the measured spectral centroid.
    smooth = np.convolve(upper, np.hanning(5) / 2, mode="same")
    level = _db(smooth)
    target_db = np.clip(event.level_db - 1, -35, -30)
    amount = _ramp((level + 42) / 14)
    peak = max(float(level.max()), target_db)
    reduction = np.clip(peak - target_db, 3, 16)
    gain = 10 ** (-reduction / 20)
    ref = (hz >= 7000) & (hz < 14000)
    weights = power[inside][:, ref].sum(axis=0)
    center = np.clip((weights @ hz[ref]) / max(weights.sum(), 1e-20), 7800, 10500)
    width = 2100
    f = np.fft.rfftfreq(len(mid), 1 / RATE)
    rng = np.random.default_rng(event.center)
    carrier = np.fft.irfft(
        np.fft.rfft(rng.standard_normal(len(mid))) * np.exp(-0.5 * ((f - center) / width) ** 2), n=len(mid)
    )
    carrier /= max(np.std(carrier), 1e-12)
    envelope = np.interp(np.arange(len(mid)), positions + size // 2, np.sqrt(smooth))
    synth = spectrum(carrier * envelope)
    # Match energy in the reconstructed band while retaining a little of the
    # original phase and spectral detail. Avoid reintroducing the entire original peak.
    original_energy = (abs(z * mask) ** 2).sum()
    ratio = np.sqrt(original_energy / max((abs(synth * mask) ** 2).sum(), 1e-20))
    rebuilt = gain * (0.10 * z + np.sqrt(0.99) * ratio * synth)
    difference = (rebuilt - z) * mask * amount[:, None]
    delta = np.zeros(len(mid))
    for i, frame in zip(positions, np.fft.irfft(difference, n=size)):
        delta[i : i + size] += win * frame / 3
    t = np.arange(2 * half)
    fade = _ramp(t / (3 * STEP)) * _ramp((2 * half - t) / (3 * STEP))
    return start, segment[size:-size] + (delta[size:-size] * fade)[:, None]


def reconstruct(audio):
    """Return a listening copy and accepted events. Never write to the source recording."""
    result = audio
    applied = []
    if len(audio) < RATE:
        return result, applied
    for event in detect(audio):
        start, patch = _patch(audio, event)
        # The pre-master float recording may already exceed full scale. Never raise
        # an existing over-range peak or create one in the other channel.
        limits = np.maximum(1.0, np.max(np.abs(audio[start : start + len(patch)]), axis=0))
        if not np.isfinite(patch).all() or np.any(np.max(np.abs(patch), axis=0) > limits):
            continue
        if result is audio:
            result = audio.copy()
        result[start : start + len(patch)] = patch
        applied.append(event)
    return result, sorted(applied, key=lambda event: event.center)
