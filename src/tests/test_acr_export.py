"""Model-free regressions for the experimental ACR listening master."""

from pathlib import Path
import tempfile
import unittest

import numpy as np
import soundfile

from acemusic.acr_export import _side_pass, _texture_pass, listening_master, write_acr_audio
from acemusic.audio_output import RATE, write_audio


class ListeningMaster(unittest.TestCase):
    def test_clean_tone_and_silence(self):
        t = np.arange(2 * RATE) / RATE
        for x in (np.zeros((len(t), 2), dtype="f"), np.column_stack([0.1 * np.sin(2 * np.pi * 440 * t)] * 2).astype("f")):
            x.flags.writeable = False
            before = x.copy()
            with tempfile.TemporaryDirectory() as folder:
                plain, enhanced = Path(folder) / "plain.wav", Path(folder) / "acr.wav"
                write_audio(x, plain, "wav")
                self.assertEqual(write_acr_audio(x, enhanced, "wav"), (0, 0, 0))
                np.testing.assert_array_equal(soundfile.read(plain, dtype="int32")[0], soundfile.read(enhanced, dtype="int32")[0])
            np.testing.assert_array_equal(x, before)

    def test_short_signal(self):
        x = np.zeros((1000, 2), dtype="f")
        master, counts = listening_master(x)
        self.assertEqual(counts, (0, 0, 0))
        self.assertEqual(master.shape, x.shape)
        np.testing.assert_array_equal(master, x)

    def test_sustained_stereo_tone_not_repaired(self):
        t = np.arange(2 * RATE) / RATE
        side = 0.15 * np.sin(2 * np.pi * 9300 * t)
        x = np.column_stack([side, -side]).astype("f")
        self.assertIs(_side_pass(x)[0], x)
        self.assertIs(_texture_pass(x)[0], x)
