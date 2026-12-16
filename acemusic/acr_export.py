"""Experimental, opt-in ACR listening master.

Keep the original recording immutable. The initial mid/side passes operate
on decoder PCM; the final texture pass operates on the official listening
master, before format encoding. No song-specific timings or lyrics.
"""

from pathlib import Path
from tempfile import NamedTemporaryFile

import numpy as np
import soundfile
from scipy.ndimage import binary_closing, gaussian_filter, gaussian_filter1d

from .acr import _ramp, reconstruct
from .audio_output import BLOCK, FORMATS, RATE, processed_range, track_gain

SCALE = 2**23


def _db(power):
    return 10 * np.log10(np.maximum(power, 1e-22))


def _side_features(audio):
    n, step = 576, 96
    w = np.hanning(n)
    frames = np.lib.stride_tricks.sliding_window_view(audio, n, axis=0)[::step]
    for j in range(0, len(frames), 256):
        s = np.fft.rfft(frames[j : j + 256] * w, axis=-1)
        z = np.stack([s.mean(1), (s[:, 0] - s[:, 1]) / 2], axis=1)
        p = abs(z) ** 2 * (2 / (n * (w @ w)))
        b = [round(i * n / RATE) for i in (0, 1200, 3200, 5200, 8000, 12000, 16000, 20000)]
        bands = [10 * np.log10(np.maximum(p[:, :, l:r].sum(-1), 1e-30)) for l, r in zip(b, b[1:])]
        high = p[:, :, b[3] : b[-1]]
        yield np.stack(
            bands + [
                10 * np.log10(np.maximum(high.sum(-1), 1e-30)),
                10 * np.log10(np.maximum(high.max(-1) / high.sum(-1).clip(1e-25), 1e-30)),
                (high.argmax(-1) + b[3]) * RATE / n,
            ],
            axis=-1,
        )


def _side_peaks(features):
    x = features[:, 1, 7]
    k = np.arange(120, len(x) - 120)
    k = k[(x[k] >= x[k - 1]) & (x[k] > x[k + 1]) & (x[k] > -57)]
    offsets = np.arange(10, 36)
    ref = np.maximum(np.median(x[k[:, None] + offsets], 1), np.median(x[k[:, None] - offsets], 1))
    level = x[k] - ref
    selected = []
    for j in np.argsort(-level):
        i = k[j]
        if level[j] < 10:
            break
        if any(abs(i - q[0]) < 30 for q in selected):
            continue
        selected.append((i, round(float(level[j]), 1)))
    return sorted(selected)


def _side_pass(audio):
    """Repair only isolated high-frequency side-dominant transients.

    This heuristic is experimental: a stereo percussion attack can have similar
    features. Keep it opt-in and validate against clean recordings.
    """
    if len(audio) < RATE:
        return audio, []
    features = np.concatenate(list(_side_features(audio)))
    events = []
    result = audio
    for i, prominence in _side_peaks(features):
        peak = features[i, 1, 7]
        if prominence < 20 or peak < -33 or peak - features[i, 0, 7] < 0.5 or features[i, 1, 9] < 7500:
            continue
        if np.count_nonzero(features[i - 18 : i + 19, 1, 7] > peak - 10) > 12:
            continue
        center = round((i * 0.002 + 0.006) * RATE)
        if events and center - events[-1] < 2880:
            continue
        size = 576
        x = audio[center - 2016 : center + 2016].astype("d")
        side = (x[:, 0] - x[:, 1]) * 0.5
        win = np.hanning(size + 1)[:-1]
        f = np.fft.rfftfreq(size, 1 / RATE)
        mask = _ramp((f - 5200) / 2600) * _ramp((18500 - f) / 3000)
        strength = np.clip((prominence - 12) * 0.62, 5, 13)
        diff = np.zeros(len(side))
        for j in range(0, len(side) - size + 1, 72):
            z = np.fft.rfft(win * side[j : j + size])
            diff[j : j + size] += win * np.fft.irfft(z * mask, n=size) / 3
        t = np.arange(-1440, 1440)
        q = diff[size:-size] * _ramp((1440 - abs(t)) / 720) * (1 - 10 ** (-strength / 20))
        y = x[size:-size] + np.stack([-q, q], axis=1)
        if not np.isfinite(y).all() or np.any(abs(y).max(0) > np.maximum(1, abs(x[size:-size]).max(0))):
            continue
        if result is audio:
            result = audio.copy()
        result[center - 1440 : center + 1440] = y
        events.append(center)
    return result, events


def _scan(audio):
    n = 768
    w = np.hanning(n)
    f = np.fft.rfftfreq(n, 1 / RATE)
    frames = np.lib.stride_tricks.sliding_window_view(audio, n, axis=0)[::96]
    out = []
    for k in range(0, len(frames), 500):
        z = np.fft.rfft(frames[k : k + 500] * w)
        p = abs(np.stack([z.mean(1), (z[:, 0] - z[:, 1]) * 0.5], 1)) ** 2 * 2 / (n * (w @ w))

        def band(l, r, p=p):
            return _db(p[:, :, (f >= l) & (f < r)].sum(-1))

        def flat(v):
            return _db(v).mean(-1) - _db(v.mean(-1))

        out.append(np.stack([
            band(200, 1200), band(1200, 3000), band(3125, 6500), band(6500, 13000),
            band(3125, 13000), flat(p[:, :, 50:105]), flat(p[:, :, 105:204]),
            flat(p[:, :, 50:204]), band(3500, 6020), band(7800, 11800),
            band(3000, 4500), band(4500, 6500), band(13000, 18000),
        ], axis=-1))
    return np.concatenate(out)


def _detect(features):
    m, s = gaussian_filter1d(features, 2, axis=0).transpose(1, 2, 0)
    high = m[4]
    sep = high - s[4]
    balance = high - m[1]
    broad = (m[5] > -11.5) & (m[6] > -11) & (m[7] > -12)
    hit = (high > -39.5) & (sep > 6) & (balance > 4.5) & broad
    ok = (high > -45) & (sep > 3) & (balance > 0) & (m[7] > -13)
    cuts = np.flatnonzero(np.diff(np.r_[False, binary_closing(hit, iterations=5), False])).reshape(-1, 2)
    events = []
    for l, r in cuts:
        idx = np.flatnonzero(hit[l:r]) + l
        if len(idx) < 12 or r - l > 128 or not (max(sep[idx]) >= 8 and np.median(balance[idx]) > 6.5):
            continue
        i = idx[np.argmax(high[idx])]
        if high[i] < -37.5 or np.max(m[1, i + 10 : i + 125], initial=-90) < -47:
            continue
        while l > 0 and ok[l - 1] and l > idx[0] - 12:
            l -= 1
        while r < len(ok) and ok[r] and r < idx[-1] + 12:
            r += 1
        start = round(l * 0.002 - 0.004, 3)
        end = round(r * 0.002 + 0.018, 3)
        if start < 0.03 or end > len(high) * 0.002 - 0.035:
            continue
        if events and start < events[-1][1] and i * 0.002 + 0.008 - events[-1][2] < 0.08:
            events[-1][1] = end
            continue
        if events and events[-1][1] > start:
            boundary = round((start + events[-1][1]) * 0.5, 3)
            events[-1][1] = start = boundary
        events.append([
            start, end, round(i * 0.002 + 0.008, 3), high[i],
            np.median(m[10, idx] - m[11, idx]), np.median(m[3, idx] - m[2, idx]), np.median(sep[idx]),
        ])
    return events


def _profile(audio):
    frames = np.lib.stride_tricks.sliding_window_view(audio.mean(1), 960)[::96]
    return abs(np.fft.rfft(frames * np.hanning(960))) ** 2


def _shape(audio):
    p = _profile(audio)[:, 64:250]
    v = p.mean(0)
    total = v.sum()
    if total <= 1e-20:
        return p.sum(1), 0.0, 0.0
    return p.sum(1), np.average(np.arange(64, 250) * 50, weights=v), _db(v.max() / v.mean())


def _resonant(audio):
    profile = _profile(audio).mean(0)
    bins = np.rint(np.array([3800, 4700, 5540, 6260, 7900, 8940, 10350, 11250]) / 50).astype(int)
    contrast = _db(gaussian_filter1d(profile, 1.8)[bins]) - _db(gaussian_filter1d(profile, 8.0)[bins])
    band = profile[65:250]
    return (
        band.mean() > 1e-20
        and np.median(contrast) >= 0.45
        and np.sum(contrast > 0.85) >= 3
        and _db(band.max() / band.mean()) >= 5.5
    )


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

    return np.rint(ola[n:-n, 0] * ramp * SCALE) / SCALE




def _pick(audio, row):
    a, b, _peak, loud, lower, upper, sep = row
    if sep < 9 or loud < -36 or b - a < 0.060:
        return None
    low = round(np.clip(3520 - 64 * lower + 55 * max(0, upper), 3000, 5050))
    cut = np.clip(3.25 + 0.135 * (loud + 26), 1.2, 4.1) * np.clip(sep / 18, 0.68, 1)
    l, r = round(a * RATE), round(b * RATE)
    original = audio[l:r]
    if l < 960 or r + 960 > len(audio) or len(original) < 960 or not _resonant(original):
        return None
    env, centroid, peak = _shape(original)
    if np.std(env) <= 1e-20:
        return None
    mid = audio[l - 960 : r + 960].mean(1)
    for light in (False, True):
        choices = []
        for seed in range(l, l + 5):
            delta = _texture(mid, low, cut * (0.53 if light else 1), seed, light)
            y = original + delta[:, None]
            e, c, p = _shape(y)
            if np.std(e) <= 1e-20:
                continue
            corr = np.corrcoef(e, env)[0, 1]
            if corr > 0.965 and abs(c - centroid) < 260 and p < peak and np.isfinite(y).all() and np.max(abs(y)) < 1:
                score = p + abs(c - centroid) / 155 + 35 * (1 - corr)
                choices.append((score, y))
        if choices:
            return l, r, min(choices, key=lambda v: v[0])[1]
    return None


def _texture_pass(audio):
    if len(audio) < RATE:
        return audio, []
    result = audio
    events = []
    for row in _detect(_scan(audio)):
        patch = _pick(audio, row)
        if patch is None:
            continue
        l, r, y = patch
        if result is audio:
            result = audio.copy()
        result[l:r] = y
        events.append((l, r))
    return result, events


def listening_master(audio):
    """Match the official 24-bit listening master before final texture repair."""
    a, first = reconstruct(audio)
    b, side = _side_pass(a)
    gain = track_gain(b)
    master = np.empty(b.shape, dtype=np.float64)
    for start in range(0, len(b), BLOCK):
        end = min(start + BLOCK, len(b))
        chunk = processed_range(b, start, end, gain)
        master[start:end] = np.rint(chunk * SCALE).clip(-SCALE, SCALE - 1) / SCALE
    master, final = _texture_pass(master)
    return master, (len(first), len(side), len(final))


def write_acr_audio(audio, destination, kind):
    """Encode an already mastered signal exactly once; never modify source PCM."""
    master, counts = listening_master(audio)
    settings = FORMATS[kind][1] or dict(format="WAV", subtype="PCM_24")
    destination = Path(destination)
    with NamedTemporaryFile(dir=destination.parent, delete=False) as temporary:
        path = Path(temporary.name)
    try:
        with soundfile.SoundFile(str(path), "w", samplerate=RATE, channels=2, **settings) as output:
            for start in range(0, len(master), BLOCK):
                output.write(master[start : start + BLOCK])
        path.replace(destination)
    finally:
        path.unlink(missing_ok=True)
    return counts
