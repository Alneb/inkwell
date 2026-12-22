# Filters

A filter is a program that changes the pages after they are rendered and before the driver gets them.
It can darken, thin, stamp or crop them. inkwell runs none by default.

```json
"filters": [
  { "name": "choke",
    "command": ["/usr/bin/python3", "-I", "/usr/share/inkwell/filters/choke.py"],
    "params": { "r_text_um": 25 },
    "timeout_s": 300 }
]
```

They run in this order. `"enabled": false` skips one.

## Included: `choke.py`

Refilled or cheap ink often spreads, and black text looks bold. This filter makes solid black a little
thinner to make up for it. Colours and greys are not changed. It takes about ten seconds and 1 GB of
memory for an A4 page in the best quality.

| parameter | default | |
|---|---|---|
| `r_text_um` | 25 | how much to take off the edges of text, in µm |
| `r_solid_um` | 60 | the same for large black areas |
| `min_stroke_um` | 80 | lines are never made thinner than this |

The defaults were measured on one Deskjet 2050 with refilled ink. Print a page of small text and try
others.

## Writing one

- It reads a CUPS raster stream on standard input and writes one to standard output, with the same
  pages and unchanged page headers.
- The parameters come as JSON in the last argument.
- Lines on standard error go to inkwell's log.

If a filter fails, takes too long or writes something wrong, inkwell logs it and prints the page
without it.

For Python, `rasterfilter.py` does the reading and writing. You write one function; `choke.py` is an
example:

```python
import os, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import rasterfilter

def apply(page, params, log):
    ...              # change page.data
    return True      # False: leave the page as it was

if __name__ == '__main__':
    raise SystemExit(rasterfilter.main('my-filter', apply))
```
