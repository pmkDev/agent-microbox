"""The Rust library and the TypeScript module compute what Python's zlib does."""

import ctypes
import pathlib
import subprocess
import unittest
import zlib

ROOT = pathlib.Path(__file__).parent
TEXT = "a box with three toolchains"
SCRIPT = """
import { crc32 } from "./web/dist/crc32.js";
console.log(crc32(new TextEncoder().encode(process.argv[1])));
"""


class AgreementTest(unittest.TestCase):
    def test_rust_agrees(self) -> None:
        engine = ctypes.CDLL(str(ROOT / "engine/target/release/libengine.so"))
        engine.engine_crc32.argtypes = [ctypes.c_char_p, ctypes.c_size_t]
        engine.engine_crc32.restype = ctypes.c_uint32
        data = TEXT.encode()
        self.assertEqual(engine.engine_crc32(data, len(data)), zlib.crc32(data))

    def test_typescript_agrees(self) -> None:
        command = ["node", "--input-type=module", "--eval", SCRIPT, TEXT]
        output = subprocess.run(command, cwd=ROOT, check=True, capture_output=True, text=True)
        self.assertEqual(int(output.stdout), zlib.crc32(TEXT.encode()))
