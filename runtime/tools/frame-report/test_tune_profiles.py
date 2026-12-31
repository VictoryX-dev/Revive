import re
import unittest

from tune_profiles import PINS, profiles


class TuneProfilesTests(unittest.TestCase):
    def test_auto_and_explicit_hot_loop_guards(self):
        first = ["nohoistwide", "nofixed", "aggressivesinkrematwide"]
        self.assertEqual(profiles("0123456789abcdef"), first)
        for shader in ("bad01f53f53248e5", "117143a278e9a631"):
            with self.subTest(shader=shader):
                self.assertEqual(profiles(shader), [*first, "wideloads"])

    def test_pressure_pins_try_the_other_no_licm_policy_first(self):
        first = ["aggressivesinkrematwide", "balancedrematwide", "nofixed"]
        self.assertEqual(profiles("922e1d0ee1e19a85"), [*first, "nohoistwide"])
        for shader in ("5d31643ffcd84085", "919bafe017d59512"):
            with self.subTest(shader=shader):
                self.assertEqual(profiles(shader), [*first, "nohoist"])

    def test_fourth_trial_keeps_the_pinned_pressure_policy(self):
        self.assertEqual(profiles("be6ce5d849d51127"),
                         ["nohoistwide", "nofixed", "aggressivesinkrematwide", "balancedsinkrematwide"])
        self.assertEqual(profiles("9c15f00bc28065f6"),
                         ["nohoistwide", "nofixed", "balancedrematwide", "aggressivesinkremat"])
        self.assertEqual(profiles("a3d1a26ad0c8c2cd"),
                         ["nohoistwide", "balancedrematwide", "aggressivesinkrematwide", "nofixedremat"])
        self.assertEqual(profiles("5a51983c7d66607b"),
                         ["nohoistwide", "nofixed", "balancedrematwide", "standard"])

    def test_all_pins_get_three_distinct_policies_then_one_rust_config_change(self):
        rust = (PINS.parent.parent / "by_hash.rs").read_text(encoding="utf-8")
        parser = rust.split("impl OptProfile {")[1].split("const PROFILES:")[0]
        canonical = set(re.findall(r'^\s*"([a-z]+)"\s*(?:\||=>)', parser, re.MULTILINE))
        pressure = (PINS.parent.parent / "bitcode/opt/pressure.rs").read_text(encoding="utf-8")
        configs = {name.lower(): dict(re.findall(r"(\w+): ([\w:]+),", fields))
                   for name, fields in re.findall(r"OptProfile::(\w+) => OptConfig \{([^}]+)\}", pressure)}
        pins = re.findall(r"0x([0-9a-f]{16}),\s*OptProfile::(\w+)", PINS.read_text(encoding="utf-8"))
        self.assertTrue(pins)
        for shader, pin in pins:
            with self.subTest(shader=shader, pin=pin):
                ranked = profiles(shader)
                self.assertEqual(ranked, profiles(shader))
                self.assertLessEqual(set(ranked), canonical)
                self.assertNotIn(pin.lower(), ranked)
                self.assertNotIn("auto", ranked)
                self.assertEqual(len(ranked), 4)
                self.assertEqual(len(set(ranked)), 4)
                for family in ("nohoist", "nofixed", "balanced", "aggressive"):
                    count = sum(token.startswith(family) for token in [pin.lower(), *ranked[:3]])
                    self.assertLessEqual(count, 1)
                before, after = configs[pin.lower()], configs[ranked[3]]
                self.assertEqual(before.keys(), after.keys())
                changed = {key for key in before if before[key] != after[key]}
                self.assertIn(changed, ({"wide_shifted_loads"}, {"sink_remat"}))

    def test_requires_a_single_canonical_nonzero_hash(self):
        for shader in (None, 1, "", "*", "0000000000000000", "0123456789abcde", "0123456789abcdef0",
                       "0123456789abcdeF", "0123456789abcdeg", "0x0123456789abcdef",
                       "0123456789abcdef\n", "0123456789abcdef,*=auto"):
            with self.subTest(shader=shader), self.assertRaises(ValueError):
                profiles(shader)
