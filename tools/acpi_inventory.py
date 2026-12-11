"""Inventory an offline Windows registry export; never access the registry."""

import argparse
import hashlib
import io
import json
from pathlib import Path
import re
import struct


VALUE = re.compile(r'(@|"(?:[^"\\]|\\.)*")\s*=\s*(.*)')
HEX_BYTE = re.compile(r"[0-9a-fA-F]{2}")
ACPI_ROOT = "hkey_local_machine\\hardware\\acpi"


def unquote(value):
    return re.sub(r'\\([\\"])', r'\1', value[1:-1])


def registry_values(stream):
    """Stream relevant values, buffering only one ACPI binary value."""
    key = ""
    pending = None

    def finish(error=None):
        nonlocal pending
        if pending is not None:
            item = pending
            pending = None
            yield item[0], item[1], "table", bytes(item[2]), item[3], error

    def append_fragment(item, fragment):
        for token in fragment.split(","):
            token = token.strip()
            if not token or HEX_BYTE.fullmatch(token) is None:
                return False
            item[2].append(int(token, 16))
        return True

    for line_number, line in enumerate(stream, 1):
        text = line.strip()
        if text.startswith("[") and text.endswith("]"):
            yield from finish("unterminated_hex")
            key = text[1:-1]
            continue
        if pending is None:
            match = VALUE.fullmatch(text)
            if not match:
                continue
            name, body = match.groups()
            name = "@" if name == "@" else unquote(name)
            if name.casefold() == "biosversion" and body.startswith('"') and body.endswith('"'):
                yield key, name, "bios", unquote(body), line_number, None
                continue
            lower_key = key.casefold()
            if not (lower_key == ACPI_ROOT or lower_key.startswith(ACPI_ROOT + "\\")):
                continue
            if not body.lower().startswith("hex:"):
                continue
            pending = (key, name, bytearray(), line_number)
            text = body[4:]
        continued = text.endswith("\\")
        fragment = text[:-1].rstrip() if continued else text
        if continued and fragment.endswith(","):
            fragment = fragment[:-1]
        if not append_fragment(pending, fragment):
            yield from finish("invalid_hex")
            continue
        if not continued:
            yield from finish()
    yield from finish("unterminated_hex")


def inventory(source, output):
    """Write exact table bytes and a provenance manifest from an offline file."""
    source = Path(source).resolve()
    output = Path(output)
    output.mkdir(parents=True, exist_ok=True)
    tables = []
    bios = []
    with source.open("rb") as raw:
        digest = hashlib.file_digest(raw, "sha256").hexdigest()
        raw.seek(0)
        bom = raw.read(4)
        raw.seek(0)
        encoding = "utf-16" if bom[:2] in (b"\xff\xfe", b"\xfe\xff") else "utf-8-sig"
        with io.TextIOWrapper(raw, encoding=encoding) as stream:
            for key, name, kind, data, line, parse_error in registry_values(stream):
                provenance = {"registry_key": key, "registry_value": name, "line": line}
                if kind == "bios":
                    bios.append({**provenance, "value": data})
                    continue
                if not isinstance(data, bytes):
                    continue
                if len(data) < 4 or data[:4] not in (b"DSDT", b"SSDT"):
                    continue
                entry = {**provenance, "signature": data[:4].decode("ascii"),
                    "length": None, "actual_length": len(data), "revision": None,
                    "checksum": None, "checksum_mod256": None, "oem_id": None,
                    "oem_table_id": None, "sha256": hashlib.sha256(data).hexdigest(),
                    "valid": False}
                if len(data) >= 24:
                    entry["length"] = struct.unpack_from("<I", data, 4)[0]
                    entry["revision"] = data[8]
                    entry["checksum"] = data[9]
                    entry["oem_id"] = data[10:16].decode("ascii", "replace")
                    entry["oem_table_id"] = data[16:24].decode("ascii", "replace")
                    entry["checksum_mod256"] = sum(data) % 256
                if parse_error:
                    entry["error"] = parse_error
                elif len(data) < 36:
                    entry["error"] = "invalid_length"
                else:
                    if entry["length"] < 36 or entry["length"] != len(data):
                        entry["error"] = "invalid_length"
                    elif entry["checksum_mod256"]:
                        entry["error"] = "invalid_checksum"
                    else:
                        table_hash = entry["sha256"]
                        relative = "tables/" + table_hash + ".aml"
                        target = output / relative
                        target.parent.mkdir(parents=True, exist_ok=True)
                        if target.exists():
                            if target.read_bytes() != data:
                                raise ValueError(f"existing table does not match source: {target}")
                        else:
                            target.write_bytes(data)
                        entry["valid"] = True
                        entry["file"] = relative
                tables.append(entry)
    manifest = {"schema_version": 1, "source": {"path": str(source), "sha256": digest},
        "bios_version_evidence": bios, "tables": tables,
        "counts": {"candidates": len(tables), "valid": sum(t["valid"] for t in tables),
                   "invalid": sum(not t["valid"] for t in tables),
                   "unique_valid_blobs": len({t["sha256"] for t in tables if t["valid"]})}}
    (output / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    return manifest


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    print(json.dumps(inventory(args.source, args.output)))


if __name__ == "__main__":
    main()