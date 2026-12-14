"""The language model's prompt holds the description and lyrics; values the request gives
(duration, tempo, key, metre) are written into the plan as the model writes it, and the model
writes the fields after each from there."""

from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from acemusic.lm import contract
from acemusic.lm.stages import LMStages
from acemusic.options import validate_options


class Characters:
    """A tokenizer with one id per character, enough to drive the stage protocol."""

    def encode(self, text, add_special_tokens=False):
        return [ord(c) for c in text]

    def decode(self, ids, skip_special_tokens=False):
        return "".join(chr(i) for i in ids)


class ScriptedLM(LMStages):
    """Writes a fixed plan (going on after the fields already written) and three music
    tokens; records the prompt of each stage and the plan text each plan pass starts from."""

    PLAN = ["bpm: 176", "caption: A song", "duration: 55", "keyscale: E major", "language: en", "timesignature: 4"]

    def __init__(self):
        self.tokenizer = Characters()
        self.first, self.last = 100_000, 100_010
        self.think_id = ord(">")
        self.prompts = []
        self.starts = []

    def sample(self, state, *, seed, limit, cancel, emit):
        self.prompts.append(self.decode(state["prefix"]))
        if state["stage"] == "plan":
            written = self.decode(state["ids"]) or "<think>\n"
            self.starts.append(written)
            keys = [line.split(":")[0] for line in written.splitlines()[1:]]
            rest = self.PLAN[[line.split(":")[0] for line in self.PLAN].index(keys[-1]) + 1 :] if keys else self.PLAN
            state["ids"] = self.encode(written + "".join(line + "\n" for line in rest) + "</think>")
            return "stop", self.think_id
        state["music_tokens"].extend([1, 2, 3])
        state["ids"].extend([self.first + 1, self.first + 2, self.first + 3])
        return "stop", None


class PromptTest(unittest.TestCase):
    def test_audio_retake_rewrites_duration_without_replanning(self):
        lm, events = ScriptedLM(), []
        options = validate_options({"caption": "A song", "duration": 80, "abc": False})
        old_plan = "<think>\nbpm: 176\ncaption: A song\nduration: 55\nkeyscale: E major\n</think>"
        old_prefix = "legacy chat\n" + old_plan + "\n\n"
        state = {
            "stage": "music",
            "plan": old_plan,
            "prefix": lm.encode(old_prefix),
            "metadata": contract.parse_cot_metadata(old_plan),
            "condition": {"duration_seconds": 55},
            "ids": [lm.first + 4],
            "music_tokens": [4],
            "retake_plan_duration": 80,
        }
        with TemporaryDirectory() as path:
            lm.run(
                {"options": options, "state": state, "cancel": str(Path(path) / "cancel")},
                lambda event, **v: events.append((event, v)),
            )
        self.assertEqual(lm.prompts, [old_prefix.replace("duration: 55", "duration: 80")])
        self.assertEqual(lm.starts, [])
        self.assertEqual(state["music_tokens"], [4, 1, 2, 3])
        self.assertEqual(state["ids"], [lm.first + i for i in (4, 1, 2, 3)])
        self.assertEqual(state["metadata"]["duration"], 80)
        self.assertEqual(state["condition"]["duration_seconds"], 55)
        self.assertNotIn("retake_plan_duration", state)
        self.assertEqual(state["music_limit"], 80 * 25)

    def test_requested_values_set_the_plan(self):
        lm, events = ScriptedLM(), []
        options = validate_options(
            {
                "caption": "A song",
                "lyrics": "[Verse]\nla la",
                "duration": 30,
                "bpm": 120,
                "keyscale": "C major",
                "timesignature": 3,
                "abc": False,
            }
        )
        with TemporaryDirectory() as path:
            lm.run(
                {"options": options, "cancel": str(Path(path) / "cancel")}, lambda event, **v: events.append((event, v))
            )
        user = contract.prepare_user_prompt("A song", "[Verse]\nla la") + "\n\n# Reference\nnone\nuse_abc: false"
        self.assertEqual(lm.prompts[0], contract.build_chat_prompt(user))
        plan = next(v["metadata"] for e, v in events if e == "metadata")
        self.assertEqual(
            (plan["duration"], plan["bpm"], plan["keyscale"], str(plan["timesignature"])), (30, 120, "C major", "3")
        )
        # Each given value is in the plan before the model writes the fields after it.
        self.assertEqual(
            lm.starts,
            [
                "<think>\nbpm: 120\n",
                "<think>\nbpm: 120\ncaption: A song\nduration: 30\n",
                "<think>\nbpm: 120\ncaption: A song\nduration: 30\nkeyscale: C major\n",
                "<think>\nbpm: 120\ncaption: A song\nduration: 30\nkeyscale: C major\nlanguage: en\ntimesignature: 3\n",
            ],
        )
        # The music stage reads the plan with those values.
        self.assertIn("bpm: 120", lm.prompts[-1])

    def test_a_requested_length_under_30_seconds_stays_in_the_plan(self):
        """The DiT is told the length it renders: 20 s requested is 20 s in the plan and the condition."""
        lm, events = ScriptedLM(), []
        options = validate_options({"caption": "A song", "lyrics": "[Verse]\nla la", "duration": 20, "abc": False})
        with TemporaryDirectory() as path:
            lm.run(
                {"options": options, "cancel": str(Path(path) / "cancel")}, lambda event, **v: events.append((event, v))
            )
        metadata = next(v for e, v in events if e == "metadata")
        self.assertEqual(metadata["metadata"]["duration"], 20)
        self.assertEqual(metadata["condition"]["duration_seconds"], 20)

    def test_a_chosen_length_keeps_the_automatic_floor(self):
        """Without a requested length, a plan under 30 s is still raised to 30 s, as before."""
        lm, events = ScriptedLM(), []
        lm.PLAN = [line if not line.startswith("duration") else "duration: 12" for line in ScriptedLM.PLAN]
        options = validate_options({"caption": "A song", "lyrics": "[Verse]\nla la", "abc": False})
        with TemporaryDirectory() as path:
            lm.run(
                {"options": options, "cancel": str(Path(path) / "cancel")}, lambda event, **v: events.append((event, v))
            )
        metadata = next(v for e, v in events if e == "metadata")
        self.assertEqual(metadata["condition"]["duration_seconds"], 30)

    def test_system_message_as_trained(self):
        # Training strips trailing whitespace from the system message (Swift qwen3_5 template).
        self.assertTrue(
            contract.build_chat_prompt("u").startswith(
                "<|im_start|>system\n# Instruction\nGenerate audio semantic tokens based on the given conditions:"
                "<|im_end|>\n<|im_start|>user\nu<|im_end|>\n"
            )
        )


if __name__ == "__main__":
    unittest.main()
