import unittest

from shader_profile import profile


COMPUTE = "compute 0123456789abcdef"
DRAW = "draws: mesh 0000000000000001 + pixel 0000000000000002"


def row(ms, name):
    return f"{ms}\t1.000\t2.5000\t{name}\n"


class ProfileTests(unittest.TestCase):
    def test_compute_queue_and_synthetic_depth_mask(self):
        vertex = "draws: vertex 0000000000000001"
        lines = [
            "# report 1, 25 frames", row(0.5, COMPUTE), row(1, COMPUTE + " (compute queue)"),
            row(1, vertex + " + pixel 0000000000000001-quad-mask"),
        ]
        _, tsv = profile(lines, 1, 1)
        self.assertEqual(tsv, f"1.5000000000\t0\t0\t{COMPUTE}\n1.0000000000\t0\t0\t{vertex}\n")

    def test_weights_by_frames_and_omits_setup_and_gaps(self):
        lines = [
            "# report 1, 150 frames\n", row(99, COMPUTE),
            "# report 2, 10 frames\n", row(4, COMPUTE), row(2, DRAW),
            row(30, "between lists: waiting after " + COMPUTE),
            "# report 3, 30 frames\n", row(2, DRAW), row(0, COMPUTE),
            "# report 4, 50 frames\n", row(80, COMPUTE),
        ]
        frames, tsv = profile(lines, 2, 3)
        self.assertEqual(frames, 40)
        self.assertEqual(tsv, f"2.0000000000\t0\t0\t{DRAW}\n1.0000000000\t0\t0\t{COMPUTE}\n")

    def test_malformed_or_empty_profile_is_rejected(self):
        header = "# report 1, 20 frames\n"
        for rows in ([], [header], [header, row(1, "between lists")], [header, "1\t2"],
                     [header, row("nan", COMPUTE)], [header, row(-1, COMPUTE)],
                     ["# report 1, 0 frames\n", row(1, COMPUTE)],
                     [header, row(2, COMPUTE), header, row(1, COMPUTE)]):
            with self.subTest(rows=rows), self.assertRaises(ValueError):
                profile(rows, 1, 1)

    def test_reports_must_cover_the_requested_range(self):
        lines = ["# report 2, 10 frames", row(1, COMPUTE)]
        for first, last in ((0, 1), (2, 1), (1, 2), (2, 3)):
            with self.subTest(first=first, last=last), self.assertRaises(ValueError):
                profile(lines, first, last)
        with self.assertRaises(ValueError):
            profile(lines + ["# report 4, 10 frames", row(2, DRAW)], 2, 4)
