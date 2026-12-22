#!/usr/bin/env bash
# IPP conformance gate: runs CUPS's ipptool tests (ipp-1.1, ipp-2.0, ipp-everywhere) against a
# running inkwell printer. The PWG raster samples ipp-everywhere.test prints are not shipped with
# CUPS; they are generated here with Ghostscript's pwgraster device from CUPS's own example
# documents (the JPEGs become 4x6 in PDFs first, with Python's PIL).
#
#   tests/ipp-conformance.sh CUPS-EXAMPLES-DIR [printer-uri] [work-dir]
# CUPS-EXAMPLES-DIR is `examples` in the CUPS source tree.
# Resolutions: those inkwell advertises (RESOLUTIONS="150 300 600" by default).
set -euo pipefail
URI=${2:-ipp://127.0.0.1:8631/ipp/print}
EX=$(realpath "${1:?the examples folder of the CUPS sources}")
WORK=$(realpath -m "${3:-$(dirname "$0")/../target/ipp-conformance}")
RESOLUTIONS=${RESOLUTIONS:-150 300 600}
mkdir -p "$WORK/src"

# Sources: name -> PDF.
for n in onepage-a4 onepage-letter document-a4 document-letter; do cp -f "$EX/$n.pdf" "$WORK/src/$n.pdf"; done
for n in color gray; do
  python3 -I - "$EX/$n.jpg" "$WORK/src/$n.jpg-4x6.pdf" <<'PY'
import sys
from PIL import Image
im = Image.open(sys.argv[1]).convert("RGB")
W, H = 4 * 150, 6 * 150                       # 4x6 in at 150 dpi
if (im.width > im.height) != (W > H):
    im = im.rotate(90, expand=True)
s = min(W / im.width, H / im.height)
im = im.resize((round(im.width * s), round(im.height * s)))
page = Image.new("RGB", (W, H), "white")
page.paste(im, ((W - im.width) // 2, (H - im.height) // 2))
page.save(sys.argv[2], resolution=150)
PY
done

# type -> gs settings (cupsColorSpace / bits per colour).
declare -A CS=([black-1]="3 1" [sgray-8]="18 8" [srgb-8]="19 8" [srgb-16]="19 16" [cmyk-8]="6 8")
for r in $RESOLUTIONS; do
  for t in "${!CS[@]}"; do
    set -- ${CS[$t]}
    d="$WORK/pwg-raster-samples-${r}dpi/$t"; mkdir -p "$d"
    for src in "$WORK"/src/*.pdf; do
      n=$(basename "$src" .pdf)
      out="$d/$n-$t-${r}dpi.pwg"
      [ -s "$out" ] || gs -q -dSAFER -dBATCH -dNOPAUSE -sDEVICE=pwgraster -r"$r" \
        -dcupsColorSpace="$1" -dcupsBitsPerColor="$2" -sOutputFile="$out" "$src"
    done
  done
done

# ipptool stops at the first FILE it cannot open, even in a test that would be skipped, so the
# samples of resolutions we do not advertise exist as empty placeholders (those tests skip).
grep -o 'FILE pwg-raster-samples-[0-9]*dpi/[^ ]*' "$EX/ipp-everywhere.test" | cut -d' ' -f2 | while read -r f; do
  [ -e "$WORK/$f" ] || { mkdir -p "$WORK/$(dirname "$f")"; : > "$WORK/$f"; }
done

cp -f "$EX"/ipp-1.1.test "$EX"/ipp-2.0.test "$EX"/ipp-everywhere.test "$EX"/*.jpg "$EX"/*.pdf "$WORK/"
cd "$WORK"
ipptool -t -V 2.0 -f testfile.pdf "$URI" ipp-1.1.test ipp-2.0.test ipp-everywhere.test > ipptool.txt 2>&1 || true
pass=$(grep -c '\[PASS\]' ipptool.txt || true); fail=$(grep -c '\[FAIL\]' ipptool.txt || true); skip=$(grep -c '\[SKIP\]' ipptool.txt || true)
echo "ipptool: $pass passed, $fail failed, $skip skipped (details: $WORK/ipptool.txt)"
[ "$fail" -eq 0 ]
