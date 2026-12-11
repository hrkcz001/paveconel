"""Synthetic fixtures only: these bytes are not captured firmware."""

import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import unittest


TOOL = Path(__file__).with_name("acpi_inventory.py")
SCRATCH = Path(os.environ.get("TMPDIR", Path.home() / "AppData/Local/hermes/cache/scratch"))
ACPI_KEY = r"HKEY_LOCAL_MACHINE\HARDWARE\ACPI\SSD1\Synthetic"
BIOS_KEY = r"HKEY_LOCAL_MACHINE\HARDWARE\DESCRIPTION\System\BIOS"


def synthetic_table(signature=b"SSDT", payload=b"synthetic AML fixture"):
    table = bytearray(struct.pack("<4sIBB6s8sIII", signature, 36 + len(payload),
                                  2, 0, b"FIXTUR", b"NOTREAL ", 1, 2, 3) + payload)
    table[9] = -sum(table) % 256
    return bytes(table)


def hex_value(name, data):
    chunks = [",".join(f"{b:02x}" for b in data[i:i + 16])
              for i in range(0, len(data), 16)]
    return name + "=hex:" + ",\\\n  ".join(chunks) + "\n"


class InventoryTests(unittest.TestCase):
    def run_cli(self, root, text, encoding="utf-16"):
        source = root / "synthetic.reg"
        source.write_bytes(text.encode(encoding))
        output = root / "inventory"
        result = subprocess.run([sys.executable, "-B", str(TOOL), str(source),
                                 "--output", str(output)], capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        manifest = json.loads((output / "manifest.json").read_text(encoding="utf-8"))
        return source, output, manifest

    def test_cli_inventory_preserves_duplicate_provenance_across_boms(self):
        table = synthetic_table()
        text = ("Windows Registry Editor Version 5.00\n\n[" + ACPI_KEY + "]\n"
                + hex_value("@", table) + hex_value('"Copy"', table)
                + "\n[" + BIOS_KEY + "]\n\"BIOSVersion\"=\"F.SYNTHETIC\"\n")
        for encoding in ("utf-16", "utf-8-sig", "utf-8", "utf-16-be"):
            with self.subTest(encoding=encoding), tempfile.TemporaryDirectory(dir=SCRATCH) as tmp:
                root = Path(tmp)
                fixture = "\ufeff" + text if encoding == "utf-16-be" else text
                source, output, manifest = self.run_cli(root, fixture, encoding)
                self.assertEqual(len(manifest["tables"]), 2)
                digest = hashlib.sha256(table).hexdigest()
                self.assertEqual(manifest["source"], {"path": str(source.resolve()),
                    "sha256": hashlib.sha256(source.read_bytes()).hexdigest()})
                self.assertEqual(manifest["counts"], {"candidates": 2, "valid": 2,
                    "invalid": 0, "unique_valid_blobs": 1})
                self.assertEqual([t["registry_value"] for t in manifest["tables"]], ["@", "Copy"])
                for entry in manifest["tables"]:
                    self.assertEqual(entry["registry_key"], ACPI_KEY)
                    self.assertEqual(entry["signature"], "SSDT")
                    self.assertEqual(entry["oem_id"], "FIXTUR")
                    self.assertEqual(entry["oem_table_id"], "NOTREAL ")
                    self.assertEqual(entry["revision"], 2)
                    self.assertEqual(entry["length"], len(table))
                    self.assertEqual(entry["checksum"], table[9])
                    self.assertEqual(entry["checksum_mod256"], 0)
                    self.assertEqual(entry["sha256"], digest)
                    self.assertTrue(entry["valid"])
                    self.assertNotIn("error", entry)
                    self.assertEqual((output / entry["file"]).read_bytes(), table)
                self.assertEqual(len(list(output.glob("tables/*.aml"))), 1)
                evidence = manifest["bios_version_evidence"]
                self.assertEqual(len(evidence), 1)
                self.assertEqual(evidence[0]["registry_key"], BIOS_KEY)
                self.assertEqual(evidence[0]["registry_value"], "BIOSVersion")
                self.assertEqual(evidence[0]["value"], "F.SYNTHETIC")

    def test_cli_classifies_header_candidates_without_publishing_invalid_bytes(self):
        valid = synthetic_table(b"DSDT")
        bad_checksum = bytearray(synthetic_table())
        bad_checksum[9] ^= 1
        candidates = {"good": valid, "checksum": bytes(bad_checksum), "short": b"SSDT"}
        for name, length in (("below_header", 20), ("too_long", len(valid) + 4)):
            data = bytearray(valid)
            struct.pack_into("<I", data, 4, length)
            data[9] = 0
            data[9] = -sum(data) % 256
            candidates[name] = bytes(data)
        candidates["trailing"] = valid + b"\x00\x00"
        text = ("Windows Registry Editor Version 5.00\r\n[" + ACPI_KEY + "]\r\n"
                + "".join(hex_value('"' + name + '"', data) for name, data in candidates.items())
                + hex_value('"OtherSignature"', synthetic_table(b"FACP"))
                + hex_value('"NotAHeader"', b"not a table")
                + '"TypedHexIgnored"=hex(2):44,53,44,54\n'
                + "\n[HKEY_LOCAL_MACHINE\\SOFTWARE\\Synthetic]\n"
                + hex_value('"NotAcpi"', valid) + '@=hex:not-valid,\\\n'
                + "\n[HKEY_LOCAL_MACHINE\\HARDWARE\\ACPIExtra]\n"
                + hex_value('"PrefixIsNotAcpi"', valid)
                + "\n[" + ACPI_KEY + "]\n"
                + hex_value('"Interrupted"', valid).rstrip() + ",\\\n"
                + "[HKEY_LOCAL_MACHINE\\SOFTWARE\\Synthetic]\n"
                + hex_value('"StillNotAcpi"', valid)
                + "\n[" + ACPI_KEY + "]\n"
                + hex_value('"Malformed"', valid).rstrip() + ",zz\n"
                + hex_value('"AtEof"', valid).rstrip() + ",\\\n")
        with tempfile.TemporaryDirectory(dir=SCRATCH) as tmp:
            _, output, manifest = self.run_cli(Path(tmp), text)
            entries = {t["registry_value"]: t for t in manifest["tables"]}
            expected_errors = {"checksum": "invalid_checksum", "short": "invalid_length",
                "below_header": "invalid_length", "too_long": "invalid_length",
                "trailing": "invalid_length", "Interrupted": "unterminated_hex",
                "Malformed": "invalid_hex", "AtEof": "unterminated_hex"}
            self.assertEqual(set(entries), {"good", *expected_errors})
            self.assertEqual(manifest["counts"], {"candidates": 9, "valid": 1,
                "invalid": 8, "unique_valid_blobs": 1})
            self.assertEqual(entries["good"]["signature"], "DSDT")
            self.assertTrue(entries["good"]["valid"])
            for name, error in expected_errors.items():
                self.assertFalse(entries[name]["valid"])
                self.assertEqual(entries[name]["error"], error)
                self.assertNotIn("file", entries[name])
                self.assertEqual(entries[name]["registry_key"], ACPI_KEY)
            self.assertEqual(entries["short"]["length"], None)
            self.assertEqual(entries["trailing"]["actual_length"], len(valid) + 2)
            self.assertEqual(entries["trailing"]["sha256"], hashlib.sha256(valid + b"\x00\x00").hexdigest())
            self.assertEqual(entries["Malformed"]["sha256"], hashlib.sha256(valid).hexdigest())
            for name in ("Interrupted", "Malformed", "AtEof"):
                self.assertEqual(entries[name]["length"], len(valid))
                self.assertEqual(entries[name]["revision"], 2)
                self.assertEqual(entries[name]["checksum"], valid[9])
                self.assertEqual(entries[name]["oem_id"], "FIXTUR")
                self.assertEqual(entries[name]["oem_table_id"], "NOTREAL ")
            self.assertEqual(len(list(output.glob("tables/*.aml"))), 1)
            self.assertEqual((output / entries["good"]["file"]).read_bytes(), valid)

    def test_cli_accepts_whitespace_in_hex_continuations(self):
        table = synthetic_table()
        text = ("Windows Registry Editor Version 5.00\n[" + ACPI_KEY + "]\n"
                + hex_value('"Whitespace"', table).replace(",", ",\t"))
        with tempfile.TemporaryDirectory(dir=SCRATCH) as tmp:
            _, output, manifest = self.run_cli(Path(tmp), text, "utf-8")
            self.assertEqual(manifest["counts"], {"candidates": 1, "valid": 1,
                "invalid": 0, "unique_valid_blobs": 1})
            self.assertEqual((output / manifest["tables"][0]["file"]).read_bytes(), table)

    def test_cli_rejects_empty_hex_fields(self):
        table = synthetic_table(b"DSDT")
        tokens = [f"{byte:02x}" for byte in table]
        malformed = {
            "header": ",".join(tokens[:4] + [""] + tokens[4:]),
            "whitespace_payload": ",".join(tokens[:40] + [" \t "] + tokens[40:]),
            "before_continuation": ",".join(tokens[:16]) + ",,\\\n  " + ",".join(tokens[16:]),
            "after_continuation": ",".join(tokens[:16]) + ",\\\n  ," + ",".join(tokens[16:]),
            "trailing": ",".join(tokens) + ",",
        }
        text = ("Windows Registry Editor Version 5.00\n[" + ACPI_KEY + "]\n"
                + "".join('"' + name + '"=hex:' + value + "\n"
                          for name, value in malformed.items())
                + hex_value('"Valid"', table).replace(",", ",\t"))
        with tempfile.TemporaryDirectory(dir=SCRATCH) as tmp:
            _, output, manifest = self.run_cli(Path(tmp), text, "utf-8")
            entries = {entry["registry_value"]: entry for entry in manifest["tables"]}
            self.assertEqual(set(entries), {*malformed, "Valid"})
            self.assertEqual({name: entries[name].get("error") for name in malformed},
                             {name: "invalid_hex" for name in malformed})
            self.assertEqual(manifest["counts"], {"candidates": 6, "valid": 1,
                "invalid": 5, "unique_valid_blobs": 1})
            for name in malformed:
                self.assertFalse(entries[name]["valid"])
                self.assertNotIn("file", entries[name])
            self.assertTrue(entries["Valid"]["valid"])
            self.assertEqual(entries["Valid"]["signature"], "DSDT")
            self.assertEqual((output / entries["Valid"]["file"]).read_bytes(), table)
            self.assertEqual(len(list(output.glob("tables/*.aml"))), 1)

    def test_cli_rejects_whitespace_inside_hex_byte(self):
        table = synthetic_table()
        value = hex_value('"MalformedByte"', table).replace(",02,", ",0 2,", 1)
        text = "Windows Registry Editor Version 5.00\n[" + ACPI_KEY + "]\n" + value
        with tempfile.TemporaryDirectory(dir=SCRATCH) as tmp:
            _, output, manifest = self.run_cli(Path(tmp), text, "utf-8")
            self.assertEqual(manifest["counts"], {"candidates": 1, "valid": 0,
                "invalid": 1, "unique_valid_blobs": 0})
            self.assertEqual(manifest["tables"][0]["error"], "invalid_hex")
            self.assertFalse(manifest["tables"][0]["valid"])
            self.assertEqual(list(output.glob("tables/*.aml")), [])

    def test_cli_refuses_corrupt_existing_content_addressed_table(self):
        table = synthetic_table()
        text = "Windows Registry Editor Version 5.00\n[" + ACPI_KEY + "]\n" + hex_value("@", table)
        with tempfile.TemporaryDirectory(dir=SCRATCH) as tmp:
            root = Path(tmp)
            source, output, manifest = self.run_cli(root, text)
            target = output / manifest["tables"][0]["file"]
            target.write_bytes(b"corrupted existing output")
            result = subprocess.run([sys.executable, "-B", str(TOOL), str(source),
                                     "--output", str(output)], capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0, "must not claim that corrupt existing bytes are valid")
            self.assertIn("existing table does not match", result.stderr)
            self.assertEqual(target.read_bytes(), b"corrupted existing output")

    def test_cli_rejects_signed_hex_byte_spellings(self):
        table = synthetic_table()
        for spelling in ("+0", "-0"):
            with self.subTest(spelling=spelling), tempfile.TemporaryDirectory(dir=SCRATCH) as tmp:
                value = hex_value("@", table).replace(",00,", "," + spelling + ",", 1)
                text = "Windows Registry Editor Version 5.00\n[" + ACPI_KEY + "]\n" + value
                _, output, manifest = self.run_cli(Path(tmp), text, "utf-8")
                self.assertEqual(manifest["counts"]["valid"], 0)
                self.assertEqual(manifest["tables"][0]["error"], "invalid_hex")
                self.assertEqual(list(output.glob("tables/*.aml")), [])


if __name__ == "__main__":
    unittest.main()