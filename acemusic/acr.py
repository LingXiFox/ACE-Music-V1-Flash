"""Opt-in reconstruction of centered sibilants on 48 kHz stereo exports."""

from dataclasses import dataclass

import numpy as np
from scipy.ndimage import binary_closing, gaussian_filter, gaussian_filter1d

from .audio_output import RATE, track_gain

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


# The first pass catches high, sustained sibilants. Lower, more intermittent
# bursts need a shorter window to distinguish them from the following vowel.
def _burst_features(audio):
    size = 768  # 16 ms at 48 kHz, with a 2 ms hop
    win = np.hanning(size)
    scale = 2 / (size * (win @ win))
    frames = np.lib.stride_tricks.sliding_window_view(audio, size, axis=0)[::96]
    for start in range(0, len(frames), 384):
        left, right = np.fft.rfft(frames[start : start + 384] * win).transpose(1, 0, 2)
        mid = abs((left + right) * 0.5) ** 2 * scale
        side = abs((left - right) * 0.5) ** 2 * scale

        def flatness(power):
            return _db(power).mean(1) - _db(power.mean(1))

        # FFT bins are 62.5 Hz apart. Flatness on both sides of 6.5 kHz
        # rejects sustained notes even when one band contains a lot of noise.
        high = mid[:, 50:208]
        yield np.column_stack(
            (
                _db(high.sum(1)),
                _db(side[:, 50:208].sum(1)),
                _db(mid[:, 20:48].sum(1)),
                _db(mid[:, 48:72].sum(1)) - _db(mid[:, 72:104].sum(1)),
                _db(mid[:, 104:208].sum(1)) - _db(mid[:, 50:104].sum(1)),
                flatness(high[:, :55]),
                flatness(high[:, 55:]),
                flatness(high),
            )
        )


def _bursts(audio):
    # Measure thresholds at the listening level without mastering the input.
    frame = gaussian_filter1d(np.concatenate(list(_burst_features(audio))), 2, axis=0)
    high, side, speech, tilt, brightness, low_flat, high_flat, flat = frame.T
    offset = _db(track_gain(audio) ** 2)
    separation = high - side
    balance = high - speech
    high = high + offset
    broad = (low_flat > -11.5) & (high_flat > -11) & (flat > -12)
    hit = (high > -39.5) & (separation > 6) & (balance > 4.5) & broad
    shoulder = (high > -45) & (separation > 3) & (balance > 0) & (flat > -13)
    # Bridge gaps up to 10 ms within a single consonant.
    mask = binary_closing(hit, iterations=5)
    cuts = np.flatnonzero(np.diff(np.r_[False, mask, False])).reshape(-1, 2)
    for first, last in cuts:
        group = np.flatnonzero(hit[first:last]) + first
        if len(group) < 12 or last - first > 128 or np.median(balance[group]) <= 6.5:
            continue
        peak = group[np.argmax(high[group])]
        level = high[peak]
        focus = np.median(separation[group])
        if level < -36 or focus < 9 or np.max(speech[peak + 10 : peak + 125], initial=-200) + offset < -47:
            continue
        while first > 0 and first > group[0] - 12 and shoulder[first - 1]:
            first -= 1
        while last < len(mask) and last < group[-1] + 12 and shoulder[last]:
            last += 1
        start, stop = (first - 2) * 96, (last + 9) * 96
        if start < 960 or stop + 960 > len(audio) or stop - start < 2880:
            continue
        # More energy near 3 kHz calls for a lower transition. Keep the
        # original bottom of the consonant and reduce the cut in wide mixes.
        low = np.clip(3520 - 64 * np.median(tilt[group]) + 55 * max(0, np.median(brightness[group])), 3000, 5050)
        cut = np.clip(3.25 + 0.135 * (level + 26), 1.2, 4.1) * np.clip(focus / 18, 0.68, 1)
        yield int(start), int(stop), low, cut, level


def _shape(mid):
    frames = np.lib.stride_tricks.sliding_window_view(mid, 960)[::96]
    power = abs(np.fft.rfft(frames * np.hanning(960)))[:, 64:250] ** 2
    profile = power.mean(0)
    centroid = (profile @ (50 * np.arange(64, 250))) / max(profile.sum(), 1e-20)
    return power.sum(1), centroid, _db(profile.max()) - _db(profile.mean()), profile


def _resonant(profile):
    # Empirical center frequencies observed across Flash vocal exports.
    # Require several peaks above the local spectral envelope, not one tone.
    bins = np.rint(np.array([3800, 4700, 5540, 6260, 7900, 8940, 10350, 11250]) / 50).astype(int) - 64
    contrast = _db(gaussian_filter1d(profile, 1.8)[bins]) - _db(gaussian_filter1d(profile, 8)[bins])
    return np.median(contrast) >= 0.45 and np.count_nonzero(contrast > 0.85) >= 3


def _texture(mid, low, cut, seed, light):
    n = 960
    h = n // 8
    w = np.hanning(n + 1)[:-1]
    f = np.fft.rfftfreq(n, 1 / RATE)
    band = _ramp((f - low) / 750) * _ramp((18000 - f) / 3200)
    src = mid[:, None]

    def stft(u):
        frames = np.lib.stride_tricks.sliding_window_view(u, n, axis=0)[::h]
        return np.fft.rfft(frames * w)

    z = stft(src)
    power = abs(z) ** 2
    gain = 10 ** (-cut / 20)

    # Preserve the burst's broad spectral trajectory and loudness contour,
    # but decorrelate its fine texture with one continuous noise carrier.
    def smooth(p, width):
        return gaussian_filter(p, (1.65, 0, width * n / RATE))

    env = smooth(power, 300 if light else 465)
    fine = smooth(power, 105)
    carrier = stft(np.random.default_rng(seed).standard_normal(src.shape))
    colored = carrier * np.sqrt(env / smooth(abs(carrier) ** 2, 375).clip(1e-20))
    # Reduce the old component most at high-contrast narrow ridges.
    ridge = _ramp((_db((fine + 1e-16) / (env + 1e-16)) + 1) / 5)
    mix = (0.37 + 0.32 * ridge) if light else (0.72 + 0.245 * ridge)
    fresh = z * np.sqrt(1 - mix) + colored * np.sqrt(mix)

    def energy(v):
        return (abs(v * band) ** 2).sum(-1, keepdims=True)

    # Gain is bounded so a gap stays a gap.
    level = np.sqrt(energy(z) / energy(fresh).clip(1e-19)).clip(0.65, 1.24)
    # Soften isolated sub-10 ms spikes inside the frication only.
    trace = _db(energy(z))
    excess = np.maximum(0, trace - gaussian_filter1d(trace, 2.2, axis=0) - 1.2)
    target = fresh * level * gain * 10 ** (-np.minimum(2.5, 0.5 * excess) / 20)
    diff = np.fft.irfft((target - z) * band) * w / 3
    ola = np.zeros_like(src)
    for k, v in enumerate(diff):
        ola[k * h : k * h + n] += v.T
    r = np.arange(len(mid) - 2 * n)
    ramp = _ramp(r / (RATE * 0.014)) * _ramp((len(r) - 1 - r) / (RATE * 0.015))

    return ola[n:-n, 0] * ramp


def _burst_patch(audio, start, stop, low, cut):
    mid = audio[start - 960 : stop + 960].mean(1, dtype=np.float64)
    original = mid[960:-960]
    env, center, peak, profile = _shape(original)
    if peak < 5.5 or not _resonant(profile):
        return None
    env -= env.mean()
    norm = np.linalg.norm(env)
    # Prefer a less aggressive reconstruction over a noticeable change of
    # articulation. Use local seeds so exports leave the model RNG untouched.
    for light in (False, True):
        best = None
        best_score = np.inf
        for seed in range(start, start + 5):
            delta = _texture(mid, low, cut * (0.53 if light else 1), seed, light)
            trace, c, ratio, _ = _shape(original + delta)
            trace -= trace.mean()
            corr = (trace @ env) / max(norm * np.linalg.norm(trace), 1e-20)
            drift = abs(c - center)
            if corr <= 0.965 or drift >= 260 or ratio >= peak:
                continue
            score = ratio + drift / 155 + 35 * (1 - corr)
            if score < best_score:
                best_score = score
                best = delta
        if best is not None:
            return audio[start:stop] + best[:, None]
    return None


def _patches(audio):
    occupied = []
    for event in detect(audio):
        start, patch = _patch(audio, event)
        occupied.append((start, start + len(patch)))
        yield event, start, patch
    for start, stop, low, cut, level in _bursts(audio):
        if any(start < right and stop > left for left, right in occupied):
            continue
        patch = _burst_patch(audio, start, stop, low, cut)
        if patch is not None:
            occupied.append((start, stop))
            yield Consonant((start + stop) // 2, stop - start, float(level), short=True), start, patch


def reconstruct(audio):
    """Return a listening copy and accepted events. Never write to the source recording."""
    result = audio
    applied = []
    if len(audio) < RATE:
        return result, applied
    for event, start, patch in _patches(audio):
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
