"""Shared plumbing for inkwell's scripted raster filters.

The filter contract (docs/FILTERS.md): an executable that reads a CUPS raster stream (v1/v3,
uncompressed) on stdin and writes one on stdout, pages and headers unchanged in number and size;
parameters come as one JSON object in argv[1]; messages go to stderr. A filter must be fail-safe:
a page it cannot handle goes out unmodified. inkwell additionally checks the output and falls back
to its own input if a filter breaks that contract.
"""
import json
import shutil
import sys

import cups_raster


def log(name: str, level: str, msg: str) -> None:
    print(f'{level}: {name}: {msg}', file=sys.stderr, flush=True)


def pump(src, out, stages, logf) -> int:
    """Copy the raster stream, running every stage on every page; returns the page count.

    stages: [(name, apply(page, params, log) -> bool, params)]. A stage that raises leaves the
    page as it was. A stream this module cannot parse is copied through unmodified.
    """
    try:
        sync, endian = cups_raster.read_sync(src)
    except cups_raster.Unsupported as e:
        logf('WARNING', f'{e}: passing the stream through unmodified')
        out.write(e.consumed)
        shutil.copyfileobj(src, out)
        return 0
    out.write(sync)
    n = 0
    while (page := cups_raster.read_page(src, endian)) is not None:
        n += 1
        for name, apply, params in stages:
            backup = page.data.copy()
            try:
                apply(page, params, lambda m, n=n, name=name: logf('INFO', f'page {n}: {m}'))
            except Exception as e:          # never let a stage break the job
                page.data = backup
                logf('WARNING', f'page {n}: stage {name} failed ({e!r}): page left as it was')
        cups_raster.write_page(out, page)
    return n


def main(name: str, apply) -> int:
    """Entry point for a one-stage filter script: `<filter> [JSON params] < in > out`."""
    params = {}
    if len(sys.argv) > 1 and sys.argv[1].strip():
        try:
            params = json.loads(sys.argv[1])
            if not isinstance(params, dict):
                raise ValueError('params must be a JSON object')
        except ValueError as e:
            log(name, 'ERROR', f'bad parameters {sys.argv[1]!r}: {e}')
            return 2
    n = pump(sys.stdin.buffer, sys.stdout.buffer, [(name, apply, params)], lambda lv, m: log(name, lv, m))
    sys.stdout.buffer.flush()
    log(name, 'INFO', f'{n} page(s)')
    return 0
