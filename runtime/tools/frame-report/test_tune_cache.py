import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from tune_cache import invalidate, lookup, save
from tune_play import SETTINGS
from tune_score import score


A, B = "0123456789abcdef", "fedcba9876543210"
GROUP = {A: "nohoistwide", B: "nofixed"}
DEVICE = dict(vendor="1002", device="7550", name="Test GPU", driver="32.0.1", hardware="a" * 64)
SCOPE = dict(device=DEVICE, runtime="b" * 64, bundle="c" * 64, game="d" * 64,
             route="e" * 64, settings=SETTINGS, console="series-x")


def accepted(group):
    run = dict(ms=0.1, calls=2, fps=60, p99_ms=20, windows=10, total_windows=10)
    return {h: score([(run.copy(), dict(run, ms=0.09)) for _ in range(3)]) for h in group}


class TuneCacheTests(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.folder = Path(temp.name) / "profiles"

    def test_exact_group_replaces_instead_of_merging(self):
        self.assertEqual(lookup(self.folder, SCOPE), {})
        self.assertFalse(self.folder.exists())
        results = accepted(GROUP)
        results[A]["detail"] = r"PCI\VEN_1002"
        path = save(self.folder, SCOPE, GROUP, results)
        self.assertNotIn("VEN_", path.read_text(encoding="utf-8"))
        reordered = dict(SCOPE, settings=dict(reversed(SETTINGS.items())))
        self.assertEqual(lookup(self.folder, reordered), GROUP)
        single = {B: "nohoistwide"}
        self.assertEqual(save(self.folder, reordered, single, accepted(single)), path)
        self.assertEqual(lookup(self.folder, SCOPE), single)
        self.assertEqual(list(self.folder.iterdir()), [path])

    def test_every_scope_component_separates_entries(self):
        path = save(self.folder, SCOPE, GROUP, accepted(GROUP))
        changes = dict(runtime="1" * 64, bundle="2" * 64, game="3" * 64, route="4" * 64,
                       settings=dict(SETTINGS, FRAME_RATE="60"), console="series-s")
        devices = dict(vendor="10de", device="7551", name="Other", driver="32.0.2", hardware="5" * 64)
        for key, value in (changes | devices).items():
            other = (dict(SCOPE, device=dict(DEVICE, **{key: value})) if key in devices
                     else dict(SCOPE, **{key: value}))
            with self.subTest(key=key):
                self.assertEqual(lookup(self.folder, other), {})
                single = {A: "nofixed"}
                second = save(self.folder, other, single, accepted(single))
                self.assertNotEqual(path, second)
                self.assertEqual(lookup(self.folder, other), single)
                second.write_bytes(path.read_bytes())
                self.assertEqual(lookup(self.folder, other), {})
                self.assertEqual(lookup(self.folder, SCOPE), GROUP)

    def test_retire_only_the_exact_failed_retest(self):
        save(self.folder, SCOPE, GROUP, accepted(GROUP))
        self.assertFalse(invalidate(self.folder, SCOPE, {A: GROUP[A]}))
        self.assertFalse(invalidate(self.folder, dict(SCOPE, runtime="1" * 64), GROUP))
        self.assertEqual(lookup(self.folder, SCOPE), GROUP)
        self.assertTrue(invalidate(self.folder, SCOPE, GROUP))
        self.assertEqual(lookup(self.folder, SCOPE), {})
        self.assertFalse(invalidate(self.folder, SCOPE, GROUP))

    def test_incomplete_or_raw_identity_is_never_cached(self):
        invalid = [None, dict(SCOPE, settings={}), dict(SCOPE, settings={"X": 1}),
                   dict(SCOPE, runtime="bad"), dict(SCOPE, console=" ")]
        for source in (SCOPE, DEVICE):
            for key in source:
                partial = source.copy()
                del partial[key]
                for bad in (partial, dict(source, **{key: " "})):
                    invalid.append(bad if source is SCOPE else dict(SCOPE, device=bad))
        for key, value in dict(vendor="0000", device="xyz", name=r"PCI\VEN_1002",
                               driver="unknown", hardware="abc", PNPDeviceID="raw").items():
            invalid.append(dict(SCOPE, device=dict(DEVICE, **{key: value})))
        for scope in invalid:
            with self.subTest(scope=scope):
                with self.assertRaises(ValueError):
                    save(self.folder, scope, GROUP, accepted(GROUP))
                self.assertEqual(lookup(self.folder, scope), {})
        self.assertFalse(self.folder.exists())

    def test_all_and_only_the_tested_shaders_must_pass(self):
        results = accepted(GROUP)
        invalid = [({}, {}), (GROUP, {A: results[A]}), ({A: GROUP[A]}, results)]
        for bad in (score([]), {}, None, {"accepted": 1}, {"accepted": "true"}):
            invalid.append((GROUP, {A: results[A], B: bad}))
        for group, scores in invalid:
            with self.subTest(scores=scores), self.assertRaises(ValueError):
                save(self.folder, SCOPE, group, scores)
        for group in ({"*": "nofixed"}, {A: "balancedrematwide"}, {A: "auto"}, {A: None}):
            with self.subTest(group=group), self.assertRaises(ValueError):
                save(self.folder, SCOPE, group, accepted(group))
        self.assertFalse(self.folder.exists())

    def test_corruption_or_new_profile_exclusion_invalidates_entire_group(self):
        path = save(self.folder, SCOPE, GROUP, accepted(GROUP))
        with patch("tune_cache.profiles", return_value=[GROUP[A]]):
            self.assertEqual(lookup(self.folder, SCOPE), {})
        raw = path.read_bytes()
        record = json.loads(raw)
        for bad in (b"{", b"[]", b"{}", b"\xff", b'{"overrides": null}',
                    b'{"overrides": {}, ' + raw[1:], raw.replace(b'"version": 1', b'"version": 0')):
            path.write_bytes(bad)
            self.assertEqual(lookup(self.folder, SCOPE), {})
        for group in ({A: GROUP[A]}, {A: GROUP[A], B: "auto"}, {A: "nofixed", B: GROUP[B]}):
            path.write_text(json.dumps(dict(record, overrides=group), sort_keys=True), encoding="utf-8")
            self.assertEqual(lookup(self.folder, SCOPE), {})

    def test_failed_replace_preserves_previous_group(self):
        path = save(self.folder, SCOPE, GROUP, accepted(GROUP))
        single = {A: "nofixed"}
        with patch.object(Path, "replace", side_effect=OSError), self.assertRaises(OSError):
            save(self.folder, SCOPE, single, accepted(single))
        self.assertEqual(lookup(self.folder, SCOPE), GROUP)
        self.assertEqual(list(self.folder.iterdir()), [path])
