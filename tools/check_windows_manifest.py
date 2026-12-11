"""Verify the linked executable selects Common Controls v6 without a sidecar."""

import ctypes
from ctypes import wintypes
from pathlib import Path
import sys
import xml.etree.ElementTree as ET


def check_manifest(path):
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.LoadLibraryExW.argtypes = [wintypes.LPCWSTR, wintypes.HANDLE, wintypes.DWORD]
    kernel.LoadLibraryExW.restype = wintypes.HMODULE
    kernel.FindResourceW.argtypes = [wintypes.HMODULE, ctypes.c_void_p, ctypes.c_void_p]
    kernel.FindResourceW.restype = wintypes.HANDLE
    kernel.SizeofResource.argtypes = [wintypes.HMODULE, wintypes.HANDLE]
    kernel.SizeofResource.restype = wintypes.DWORD
    kernel.LoadResource.argtypes = [wintypes.HMODULE, wintypes.HANDLE]
    kernel.LoadResource.restype = wintypes.HANDLE
    kernel.LockResource.argtypes = [wintypes.HANDLE]
    kernel.LockResource.restype = ctypes.c_void_p
    kernel.FreeLibrary.argtypes = [wintypes.HMODULE]
    kernel.FreeLibrary.restype = wintypes.BOOL
    path = Path(path).resolve(strict=True)
    # DATAFILE | IMAGE_RESOURCE maps resources without executing the entrypoint.
    module = kernel.LoadLibraryExW(str(path), None, 0x2 | 0x20)
    if not module:
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        resource = kernel.FindResourceW(module, ctypes.c_void_p(1), ctypes.c_void_p(24))
        if not resource:
            raise AssertionError(f"{path}: embedded RT_MANIFEST #1 is missing")
        size = kernel.SizeofResource(module, resource)
        data = kernel.LockResource(kernel.LoadResource(module, resource))
        if not size or not data:
            raise ctypes.WinError(ctypes.get_last_error())
        root = ET.fromstring(ctypes.string_at(data, size))
        namespace = {"asm": "urn:schemas-microsoft-com:asm.v1"}
        dependencies = root.findall("asm:dependency/asm:dependentAssembly/asm:assemblyIdentity", namespace)
        if not any(item.get("name") == "Microsoft.Windows.Common-Controls"
                   and item.get("version") == "6.0.0.0"
                   and item.get("publicKeyToken") == "6595b64144ccf1df"
                   for item in dependencies):
            raise AssertionError(f"{path}: Common Controls v6 dependency is missing")
        print(f"PASS {path}: embedded Common Controls v6 dependency")
    finally:
        kernel.FreeLibrary(module)


if __name__ == "__main__":
    if len(sys.argv) < 2:
        raise SystemExit("Usage: python tools/check_windows_manifest.py <exe> [<exe> ...]")
    for executable in sys.argv[1:]:
        check_manifest(executable)
