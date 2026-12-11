"""Offline regressions for the original tray artwork and angular app icon."""
from contextlib import contextmanager, redirect_stdout
import hashlib
import io
from pathlib import Path
import sys
import tempfile
from typing import cast
import unittest
from unittest.mock import patch
from PIL import Image
from PIL.IcoImagePlugin import IcoImageFile

sys.path.insert(0, str(Path(__file__).resolve().parent))
import gen_icons

ORIGINAL_TRAY_SHA256 = {
    "cold": "a769147cfed68b3e8983e30eff9d7f07300670373359a1dee41337a90955b464",
    "warm": "3ab52a2f10769f9d4f4efd51a95c030c3e1e5beeb716fac434a8ac2b3f33e5d0",
    "hot": "b3fff735e5a0497bc6529f66dc2f4a716e5b8484c0655c980a235f55d91e066c",
}


@contextmanager
def generated_outputs():
    with tempfile.TemporaryDirectory(prefix="paveconel-icons-") as root:
        assets, previews = Path(root) / "assets", Path(root) / "previews"
        with patch.object(gen_icons, "ASSETS", str(assets)), patch.object(gen_icons, "ARTIFACTS", str(previews)), redirect_stdout(io.StringIO()):
            gen_icons.main()
            yield assets, previews

class IconTests(unittest.TestCase):
    def test_tray_preserves_the_original_three_symbols_pixel_for_pixel(self):
        for state, expected in ORIGINAL_TRAY_SHA256.items():
            with self.subTest(state=state):
                self.assertEqual(hashlib.sha256(gen_icons.render(state).tobytes()).hexdigest(), expected)

    def test_app_uses_outlined_hex_blades_and_a_distinct_hex_hub(self):
        icon = gen_icons.render_app_icon(256)
        self.assertEqual(icon.getpixel((128, 128)), (230, 196, 101, 255))
        self.assertEqual(icon.getpixel((30, 128)), (56, 44, 23, 255))
        self.assertEqual(icon.getpixel((0, 0)), (0, 0, 0, 0))
        self.assertEqual(icon.getpixel((128, 96)), (56, 44, 23, 255))
        # Scan through each separate shape: dark borders must flank its amber
        # interior. Do not pin an antialiased, rotated edge to one exact pixel.
        for name, left, right, y in (
            ("top blade", 80, 176, 51),
            ("left blade", 24, 112, 166),
            ("right blade", 144, 232, 166),
            ("hub", 96, 160, 128),
        ):
            with self.subTest(shape=name):
                row = [
                    cast(tuple[int, int, int, int], icon.getpixel((x, y)))
                    for x in range(left, right)
                ]
                self.assertEqual(row[0], (56, 44, 23, 255))
                self.assertEqual(row[-1], (56, 44, 23, 255))
                amber = [
                    x for x, pixel in enumerate(row)
                    if pixel[0] > 180 and pixel[1] > 140 and pixel[2] < 130
                    and pixel[3] == 255
                ]
                self.assertTrue(amber, "shape must retain an amber interior")
                # Require the outline near the fill, not elsewhere in the row.
                for side, edge in (
                    ("left", row[max(0, amber[0] - 12):amber[0]]),
                    ("right", row[amber[-1] + 1:amber[-1] + 13]),
                ):
                    with self.subTest(edge=side):
                        dark_pixels = sum(
                            max(pixel[:3]) < 30 and pixel[3] == 255 for pixel in edge
                        )
                        self.assertGreaterEqual(
                            dark_pixels, 2, f"{name} {side} edge needs a nearby dark outline"
                        )

    def test_app_blades_are_readable_at_native_shell_sizes(self):
        for size in (16, 24, 32):
            with self.subTest(size=size):
                icon = gen_icons.render_app_icon(size)
                self.assertEqual(icon.size, (size, size))
                blade = cast(tuple[int, int, int, int], icon.getpixel((size // 2, round(size * 0.29))))
                self.assertGreater(blade[0], blade[1])
                self.assertGreater(blade[1], blade[2])
                hub = cast(tuple[int, int, int, int], icon.getpixel((size // 2, size // 2)))
                self.assertGreater(hub[0], 56)
                self.assertGreater(hub[0], hub[1])
                self.assertGreater(hub[1], hub[2])

    def test_app_keeps_amber_blade_fill_at_small_shell_sizes(self):
        for size, minimum in ((16, 3), (24, 12), (32, 24)):
            with self.subTest(size=size):
                icon = gen_icons.render_app_icon(size)
                amber_pixels = sum(
                    1 for pixel in icon.get_flattened_data()
                    if pixel[0] > 180 and pixel[1] > 140 and pixel[2] < 130
                )
                self.assertGreaterEqual(amber_pixels, minimum)

    def test_raw_assets_match_the_renderers(self):
        with generated_outputs() as (assets, _):
            for state in ORIGINAL_TRAY_SHA256:
                data = (assets / f"icon_{state}.rgba").read_bytes()
                self.assertEqual(len(data), 4096)
                self.assertEqual(data, gen_icons.render(state).tobytes())
            app = (assets / "app.rgba").read_bytes()
            self.assertEqual(len(app), 256 * 256 * 4)
            self.assertEqual(app, gen_icons.render_app_icon(256).tobytes())

    def test_ico_contains_all_native_shell_sizes(self):
        sizes = {(n, n) for n in (16, 24, 32, 48, 64, 128, 256)}
        with generated_outputs() as (assets, _):
            with Image.open(assets / "paveconel.ico") as ico:
                assert isinstance(ico, IcoImageFile)
                self.assertEqual(ico.ico.sizes(), sizes)
                for size in sizes:
                    self.assertEqual(ico.ico.getimage(size).convert("RGBA").tobytes(), gen_icons.render_app_icon(size[0]).tobytes())

    def test_generation_is_deterministic_and_includes_review_previews(self):
        with generated_outputs() as (assets, previews):
            paths = list(assets.iterdir()) + list(previews.iterdir())
            self.assertEqual({p.name for p in previews.iterdir()}, {"icon_preview.png", "app_icon_preview.png", "icon_sizes_preview.png"})
            before = {str(p): hashlib.sha256(p.read_bytes()).hexdigest() for p in paths}
            gen_icons.main()
            self.assertEqual(before, {str(p): hashlib.sha256(p.read_bytes()).hexdigest() for p in paths})

    def test_repository_assets_are_fresh(self):
        repository = Path(gen_icons.ASSETS)
        with generated_outputs() as (assets, _):
            for path in assets.iterdir():
                with self.subTest(asset=path.name):
                    self.assertTrue(
                        path.read_bytes() == (repository / path.name).read_bytes(),
                        f"{path.name} is stale; regenerate it with tools/gen_icons.py",
                    )

if __name__ == "__main__":
    unittest.main()

