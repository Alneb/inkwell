#!/usr/bin/env python3
"""Stage `choke`: thin solid black so ink spread brings it back to the intended weight.

Measured on an HP Deskjet 2050 with refilled ink: edges grow
~57 um on text and ~89 um around large black areas. A single radius either leaves text heavy
or breaks Times hairlines, so the radius here depends on the local ink load and never
thins a stroke below `min_stroke_um`.

Per page, on solid neutral black only (greys and colour are left alone):
  d       distance (um) from each solid pixel to the nearest non-solid one (EDT)
  load    fraction of solid pixels in a `window_um` box around it
  r       r_text_um .. r_solid_um, linear in load between load_lo and load_hi
  half    local stroke half-width ~ max of d nearby; r is capped at half - min_stroke_um/2
  ink     clip((d - px/2 - r) / px + 1/2, 0, 1)   -> sub-pixel edges become grey, which the
          printer halftones (pcl3gui2 sends contone RGB)
"""
import numpy as np
from scipy import ndimage

DEFAULTS = {
    'r_text_um': 25.0,       # text
    'r_solid_um': 60.0,      # white on black
    'min_stroke_um': 80.0,   # never thin a stroke below this (keeps Times hairlines)
    'window_um': 400.0,
    'load_lo': 0.70,         # text stays below it
    'load_hi': 0.95,
    'solid_level': 32,       # 8-bit value at or below which a pixel counts as solid black
    'band_rows': 1024,       # processed in row bands to bound memory
}


def apply(page, params: dict, log) -> bool:
    """Rewrite page.data in place; return False (page untouched) if the format is not handled."""
    p = {**DEFAULTS, **params}
    if page.bits_per_color != 8 or page.color_order != 0 or page.channels not in (1, 3, 4):
        log(f'choke: skipping page: {page.bits_per_color} bpc, order {page.color_order}, '
            f'{page.channels} channels')
        return False
    ch = page.channels
    px = page.data[:, :page.width * ch].reshape(page.height, page.width, ch)
    if page.color_space in (3, 6):                   # K / CMYK: ink is high values
        log('choke: skipping page: subtractive colour space not handled yet')
        return False
    vis = px[..., :3] if ch == 4 else px             # RGBW: ignore W (Ghostscript writes 255)
    solid = (vis <= p['solid_level']).all(axis=2)
    if not solid.any():
        return True

    um_x, um_y = 25400.0 / page.xres, 25400.0 / page.yres
    pix_um = (um_x * um_y) ** 0.5
    margin = int(np.ceil((p['window_um'] + p['r_solid_um'] + p['min_stroke_um']) / um_y)) + 2
    win = (max(1, round(p['window_um'] / um_y)), max(1, round(p['window_um'] / um_x)))
    out = np.ones(solid.shape, np.float32)           # new ink fraction for solid pixels
    for top in range(0, page.height, p['band_rows']):
        a, b = max(0, top - margin), min(page.height, top + p['band_rows'] + margin)
        s = solid[a:b]
        if not s.any():
            continue
        d = ndimage.distance_transform_edt(s, sampling=(um_y, um_x)).astype(np.float32)
        load = ndimage.uniform_filter(s.astype(np.float32), size=win)
        t = np.clip((load - p['load_lo']) / (p['load_hi'] - p['load_lo']), 0, 1)
        r = p['r_text_um'] + t * (p['r_solid_um'] - p['r_text_um'])
        half = ndimage.maximum_filter(d, size=win)
        r = np.minimum(r, np.maximum(0, half - p['min_stroke_um'] / 2))
        ink = np.clip((d - pix_um / 2 - r) / pix_um + 0.5, 0, 1)
        lo, hi = top - a, top - a + min(p['band_rows'], page.height - top)
        out[top:top + hi - lo] = ink[lo:hi]
    value = np.round(255 * (1 - out)).astype(np.uint8)
    for c in range(3):
        vis[..., c] = np.where(solid, value, vis[..., c])
    changed = int((solid & (out < 1)).sum())
    log(f'choke: {int(solid.sum())} solid px, {changed} thinned')
    return True


if __name__ == '__main__':
    import os
    import sys
    sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))  # our own dir; -I leaves it out
    import rasterfilter
    raise SystemExit(rasterfilter.main('choke', apply))
