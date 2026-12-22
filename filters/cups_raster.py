"""Minimal CUPS raster stream reader/writer (uncompressed v1/v3, either byte order).

Ghostscript's cups device writes uncompressed v3 ("RaS3"/"3SaR"), which is what this
interim tool handles. A compressed v2 stream ("RaS2"/"2SaR") is reported as unsupported
so the caller can pass the job through untouched instead of corrupting it.
"""
import struct
from dataclasses import dataclass

import numpy as np

HEADER_SIZE = 1796          # sizeof(cups_page_header2_t)
UNCOMPRESSED = {b'RaSt': '>', b'tSaR': '<', b'RaS3': '>', b'3SaR': '<'}
COMPRESSED = {b'RaS2', b'2SaR'}


class Unsupported(Exception):
    """Not a raster variant this tool can rewrite; `consumed` holds the bytes already read."""

    def __init__(self, msg: str, consumed: bytes = b''):
        super().__init__(msg)
        self.consumed = consumed


@dataclass
class Page:
    header: bytes            # raw page header, written back unchanged
    xres: int
    yres: int
    width: int
    height: int
    bits_per_color: int
    bits_per_pixel: int
    bytes_per_line: int
    color_order: int         # 0 = chunky
    color_space: int
    data: np.ndarray         # (height, bytes_per_line) uint8, writable

    @property
    def channels(self) -> int:
        return self.bits_per_pixel // self.bits_per_color


def _u(header: bytes, endian: str, off: int) -> int:
    return struct.unpack_from(endian + 'I', header, off)[0]


def _read_exact(stream, n: int) -> bytes:
    buf = bytearray()
    while len(buf) < n:
        chunk = stream.read(n - len(buf))
        if not chunk:
            break
        buf += chunk
    return bytes(buf)


def read_sync(stream) -> tuple[bytes, str]:
    """Read the 4-byte sync word; Unsupported carries the bytes read so they can be passed on."""
    sync = _read_exact(stream, 4)
    if sync in COMPRESSED:
        raise Unsupported(f'compressed CUPS raster {sync!r}', sync)
    if sync not in UNCOMPRESSED:
        raise Unsupported(f'not a CUPS raster stream (sync {sync!r})', sync)
    return sync, UNCOMPRESSED[sync]


def read_page(stream, endian: str) -> Page | None:
    header = _read_exact(stream, HEADER_SIZE)
    if not header:
        return None
    if len(header) < HEADER_SIZE:
        raise ValueError('truncated page header')
    u = lambda off: _u(header, endian, off)
    page = Page(header=header, xres=u(276), yres=u(280), width=u(372), height=u(376),
                bits_per_color=u(384), bits_per_pixel=u(388), bytes_per_line=u(392),
                color_order=u(396), color_space=u(400), data=None)
    size = page.height * page.bytes_per_line
    raw = _read_exact(stream, size)
    if len(raw) < size:
        raise ValueError(f'truncated page data: {len(raw)} of {size} bytes')
    page.data = np.frombuffer(raw, np.uint8).reshape(page.height, page.bytes_per_line).copy()
    return page


def write_page(stream, page: Page) -> None:
    stream.write(page.header)
    stream.write(page.data.tobytes())
