"""Signal and export regressions. All fixtures are synthetic, with no model weights."""

from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import numpy as np

from acemusic.acr import RATE, reconstruct
from acemusic.engine import Executor


def sample(kind="fricative", length=0.20, onset=1.0):
    rng = np.random.default_rng(1)
    t = np.arange(RATE * 3) / RATE
    vocal = np.where((t < onset) | (t >= onset + length), 0.22, 0.035) * np.sin(2 * np.pi * 280 * t)
    audio = np.column_stack([vocal, vocal])
    count = round(length * RATE)
    f = np.fft.rfftfreq(count, 1 / RATE)
    signal = np.fft.irfft(np.fft.rfft(rng.normal(size=count)) * ((f > 6500) & (f < 10400)), n=count)
    signal *= 0.09 / np.std(signal)
    if kind == "tone":
        signal = np.sin(2 * np.pi * 9300 * t[:count]) * 0.15
    if kind == "soft":
        signal *= 0.12
    start = round(onset * RATE)
    audio[start : start + count] += np.column_stack([signal, -signal if kind == "side" else signal])
    return audio.astype("<f4")


class Reconstruction(unittest.TestCase):
    def test_local_deterministic_and_no_in_place_writes(self):
        x = sample()
        x.flags.writeable = False
        y, events = reconstruct(x)
        self.assertEqual(len(events), 1)
        self.assertAlmostEqual(events[0].center / RATE, 1.1, delta=0.03)
        self.assertEqual(y.dtype, x.dtype)
        np.testing.assert_array_equal(y, reconstruct(x)[0])
        np.testing.assert_array_equal(y[: int(0.85 * RATE)], x[: int(0.85 * RATE)])
        np.testing.assert_array_equal(y[int(1.35 * RATE) :], x[int(1.35 * RATE) :])
        before, after = [np.abs(np.fft.rfft(z.mean(axis=1))) for z in (x, y)]
        self.assertLess(np.linalg.norm(after[18000:36000]), np.linalg.norm(before[18000:36000]) / 2)
        self.assertGreater(np.linalg.norm(after[18000:36000]), np.linalg.norm(before[18000:36000]) / 50)
        self.assertLess(np.linalg.norm(after[:6000] - before[:6000]) / np.linalg.norm(before[:6000]), 1e-5)

    def test_preserve_other_sounds_and_edges(self):
        for x in (
            sample("side"),
            sample("tone"),
            sample("soft"),
            sample(length=0.06),
            sample(length=0.45),
            sample(onset=0.2),
            sample(onset=2.7),
            np.zeros((RATE, 2), "f"),
            sample()[:1000],
        ):
            y, events = reconstruct(x)
            self.assertIs(y, x)
            self.assertEqual(events, [])

    def test_short_bright_onsets_preserve_stereo_difference(self):
        x = sample(length=0.09)
        t = np.arange(len(x)) / RATE
        x[RATE : RATE + round(0.09 * RATE)] *= 1.55
        ambience = 0.001 * np.sin(2 * np.pi * 7500 * t)
        x[:, 0] += ambience
        x[:, 1] -= ambience
        y, events = reconstruct(x)
        self.assertEqual(len(events), 1)
        self.assertTrue(events[0].short)
        self.assertLess(
            np.std(np.diff(y[RATE : RATE + 3600], axis=0)), np.std(np.diff(x[RATE : RATE + 3600], axis=0)) * 0.6
        )
        np.testing.assert_allclose(y[:, 0] - y[:, 1], x[:, 0] - x[:, 1], atol=1e-7, rtol=0)
        np.testing.assert_array_equal(x[: int(0.90 * RATE)], y[: int(0.90 * RATE)])
        np.testing.assert_array_equal(x[int(1.2 * RATE) :], y[int(1.2 * RATE) :])

    def test_short_ordinary_and_tonal_notes(self):
        for kind in ("tone", "side", "soft"):
            with self.subTest(kind=kind):
                x = sample(kind, length=0.10)
                self.assertIs(reconstruct(x)[0], x)

    def test_float_master_headroom_is_per_channel(self):
        x = sample()
        x[RATE, 0] = 1.25
        replacement = x[RATE : RATE + 10].copy()
        replacement[0, 0] = 1.1
        with patch("acemusic.acr._patch", return_value=(RATE, replacement)):
            self.assertEqual(len(reconstruct(x)[1]), 1)
            replacement[0, 1] = 1.01
            self.assertIs(reconstruct(x)[0], x)
            replacement[0] = [-1.26, 0.0]
            self.assertIs(reconstruct(x)[0], x)

    def test_preserve_lower_frication_and_onset(self):
        for length in (0.1, 0.2):
            x = sample(length=length)
            x[RATE : RATE + round(length * RATE)] *= 1.6
            t = np.arange(len(x)) / RATE
            x += ((0.012 * np.sin(2 * np.pi * 5550 * t))[:, None]).astype("f")
            y, events = reconstruct(x)
            self.assertEqual(len(events), 1)
            center = round((1 + length / 2) * RATE)
            mask = slice(center - 2400, center + 2400)
            a, b = [np.fft.rfft(z[mask].mean(axis=1) * np.hanning(4800)) for z in (x, y)]
            self.assertLess(np.linalg.norm((a - b)[400:595]) / np.linalg.norm(a[400:595]), 0.001)
            self.assertLess(np.linalg.norm(b[800:1200]), np.linalg.norm(a[800:1200]) * 0.5)
            self.assertGreater(np.linalg.norm(b[800:1200]), np.linalg.norm(a[800:1200]) * 0.06)
            np.testing.assert_array_equal(x[: RATE - 4800], y[: RATE - 4800])

    def test_export_opt_in(self):
        with tempfile.TemporaryDirectory() as folder:
            engine = Executor(SimpleNamespace(out=Path(folder), fixed_window=False), lambda _: None)
            path = engine.root / "test"
            path.mkdir()
            x = sample()
            x.tofile(path / "audio.f32")
            request = dict(id="test", samples=len(x), file="out.wav", format="wav")
            with patch("acemusic.audio_output.write_audio") as ordinary:
                with patch("acemusic.acr_export.write_acr_audio", return_value=(1, 0, 0)) as enhanced:
                    engine.media("export", request)
                    engine.media("export", dict(request, acr=True))
                    engine.media("export", request)
                    self.assertEqual(ordinary.call_count, 2)
                    enhanced.assert_called_once()
                    np.testing.assert_array_equal(enhanced.call_args.args[0], x)
            self.assertEqual((path / "audio.f32").read_bytes(), x.tobytes())
