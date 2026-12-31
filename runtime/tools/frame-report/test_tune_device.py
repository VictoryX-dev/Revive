import hashlib
import io
import json
from pathlib import Path
import subprocess
import unittest
from unittest.mock import patch

from tune_device import identify


POLICY = ("2026-12-31T21:18:14.323853Z  INFO vx_gpu::queues: host device: title compute queue policy "
          'vendor_id=0x1002 device_id=0x7550 native=true mode=SeparateCompute source="REVIVE_SINGLE_QUEUE"')
PNP = r"PCI\VEN_1002&DEV_7550&SUBSYS_12341002&REV_C0\6&ABCD&0&0000"
CARD = dict(Name="AMD Radeon RX 9070 XT", DriverVersion="32.0.32031.5009", PNPDeviceID=PNP)


class DeviceTests(unittest.TestCase):
    def setUp(self):
        query = patch("tune_device.subprocess.run")
        self.run = query.start()
        self.addCleanup(query.stop)

    def identify_text(self, text=POLICY):
        with patch.object(Path, "open", return_value=io.StringIO(text)):
            return identify(Path("probe.log"))

    def test_selects_both_ids_from_queue_policy_and_hashes_only_the_exact_instance(self):
        log = ("vx_gpu::host: host device: candidate vendor_id=0x1002 device_id=0x164E\n"
               "vx_gpu::host: host device: identified AMD GPU generation device_id=0x7550\n"
               "\x1b[32m" + POLICY + "\x1b[0m\n")
        self.run.return_value.stdout = json.dumps([
            dict(CARD, PNPDeviceID=PNP.replace("7550", "164E"), Name="Integrated"),
            dict(CARD, PNPDeviceID=PNP.replace("VEN_1002", "VEN_10DE"), Name="Other vendor"),
            dict(PNPDeviceID=r"ROOT\DISPLAY\0000"), CARD])
        self.assertEqual(self.identify_text(log), dict(
            vendor="1002", device="7550", name=CARD["Name"], driver=CARD["DriverVersion"],
            hardware=hashlib.sha256(PNP.encode()).hexdigest()))
        command = self.run.call_args.args[0]
        self.assertIn("Get-CimInstance", command[-1])
        self.assertIn("Win32_VideoController", command[-1])

    def test_case_insensitive_ids_and_distinct_instances(self):
        log = POLICY.replace("0x1002", "0x10DE").replace("0x7550", "0x0AbC")
        instance = r"pci\ven_10de&dev_0abc\6&ABCD&0&"
        digests = []
        for suffix in ("one", "two"):
            self.run.return_value.stdout = json.dumps([dict(CARD, PNPDeviceID=instance + suffix)])
            row = self.identify_text(log)
            self.assertEqual((row["vendor"], row["device"]), ("10de", "0abc"))
            digests.append(row["hardware"])
        self.assertNotEqual(*digests)

    def test_incomplete_or_ambiguous_log_never_queries_windows(self):
        for log in ("", "vendor_id=0x1002 device_id=0x7550", POLICY.replace("vx_gpu::queues", "other"),
                    POLICY.replace("vendor_id=0x1002", ""), POLICY.replace("device_id=0x7550", ""),
                    POLICY.replace("0x1002", "0x0000"), POLICY.replace("0x7550", "0x0000"),
                    POLICY.replace("0x7550", "0x75500"), POLICY.replace("0x1002", "0x10Q2"),
                    POLICY + " device_id=0x164e", POLICY + "\n" + POLICY.replace("7550", "164e")):
            with self.subTest(log=log), self.assertRaises(ValueError):
                self.identify_text(log)
        self.run.assert_not_called()

    def test_rejects_missing_partial_or_ambiguous_matches_without_revealing_pnp(self):
        other = dict(CARD, PNPDeviceID=PNP + "1")
        for cards in (None, {}, [None], [], [dict(CARD, PNPDeviceID=PNP.replace("7550", "164E"))],
                      [CARD, other], [CARD, dict(other, DriverVersion=None)], [CARD, CARD],
                      [dict(CARD, Name=" ")], [dict(CARD, Name=PNP)], [dict(CARD, DriverVersion="")],
                      [dict(CARD, DriverVersion=None)], [dict(CARD, DriverVersion=123)], [{}],
                      [dict(CARD, PNPDeviceID=PNP.rsplit("\\", 1)[0])],
                      [dict(CARD, PNPDeviceID=PNP.replace("7550", "75501"))]):
            self.run.return_value.stdout = json.dumps(cards)
            with self.subTest(cards=cards), self.assertRaises(ValueError) as caught:
                self.identify_text()
            self.assertNotIn("VEN_", str(caught.exception))

    def test_query_errors_do_not_expose_command_output(self):
        self.run.return_value.stdout = "bad JSON " + PNP
        for failure in (None, FileNotFoundError(PNP), subprocess.TimeoutExpired("powershell", 15),
                        subprocess.CalledProcessError(1, "powershell", stderr=PNP)):
            self.run.side_effect = failure
            with self.subTest(failure=failure), self.assertRaises(ValueError) as caught:
                self.identify_text()
            self.assertNotIn(PNP, str(caught.exception))


if __name__ == "__main__":
    unittest.main()
