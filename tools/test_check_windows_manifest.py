"""Resource-checker regressions; never execute an application entrypoint."""
import ctypes
from pathlib import Path
import subprocess
import sys
import unittest
from unittest.mock import Mock, patch

from check_windows_manifest import check_manifest


VALID = b'''<assembly xmlns="urn:schemas-microsoft-com:asm.v1">
<dependency><dependentAssembly><assemblyIdentity
 name="Microsoft.Windows.Common-Controls" version="6.0.0.0"
 publicKeyToken="6595b64144ccf1df" processorArchitecture="*" language="*"/>
</dependentAssembly></dependency></assembly>'''
INVALID = b'<assembly xmlns="urn:schemas-microsoft-com:asm.v1"/>'


def fake_check(data):
    storage = ctypes.create_string_buffer(data)
    kernel = Mock()
    kernel.LoadLibraryExW.return_value = 1
    kernel.FindResourceW.return_value = 1
    kernel.SizeofResource.return_value = len(data)
    kernel.LoadResource.return_value = 1
    kernel.LockResource.return_value = ctypes.addressof(storage)
    with patch.object(ctypes, "WinDLL", return_value=kernel):
        # Existing source is only a path fixture; all PE resource reads are mocked.
        check_manifest(Path(__file__))
    return kernel


class ManifestCheckerTests(unittest.TestCase):
    def test_valid_dependency_and_resource_only_mapping(self):
        kernel = fake_check(VALID)
        self.assertEqual(kernel.LoadLibraryExW.call_args.args[2], 0x22)
        kernel.FreeLibrary.assert_called_once_with(1)

    def test_missing_or_wrong_dependency_is_rejected(self):
        for xml in (INVALID, VALID.replace(b'6.0.0.0', b'5.0.0.0')):
            with self.subTest(xml=xml), self.assertRaises(AssertionError):
                fake_check(xml)

    def test_optimized_python_rejects_missing_dependency(self):
        result = subprocess.run([sys.executable, "-O", str(Path(__file__).resolve()),
                                 "--probe-invalid"], capture_output=True, text=True, timeout=15)
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertNotIn("PASS ", result.stdout)
        self.assertIn("Common Controls v6 dependency is missing", result.stderr)


if __name__ == "__main__":
    if sys.argv[1:] == ["--probe-invalid"]:
        fake_check(INVALID)
    else:
        unittest.main()
