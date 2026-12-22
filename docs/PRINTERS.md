# Printers

inkwell works with HP printers that

1. are connected by **USB**,
2. have a **PPD** in HPLIP's hpcups driver, and
3. report their state over **LEDM**.

| model | print | scan | status and ink |
|---|---|---|---|
| Deskjet 2050 J510 | yes | yes | yes |

Other models are untested. If yours works, or almost does, please
[open an issue](https://github.com/Alneb/inkwell/issues).

## Checking yours

List the PPDs in the image and look for your model:

```sh
docker run --rm --entrypoint ls ghcr.io/alneb/inkwell /usr/share/ppd/hpcups | grep -i deskjet_2050
```

Then, with [USB access](INSTALL.md#2-access-to-the-printer) set up:

```sh
docker compose run --rm inkwell status
docker compose run --rm inkwell device-id
```

`status` must show the state and the cartridges. "No HP printer with a status channel (LEDM) found"
means that the printer is not visible to the container or does not offer LEDM.

## Several printers

inkwell takes the first suitable printer. Choose one with `"usb_id": "03f0:8711"` (from `lsusb`), or
with `"usb_serial"` for two of the same model. Run one inkwell for each printer.

## The printer's options

The names in `defaults`, `color_modes`, `qualities` and `media_types` come from the PPD. This lists
what yours has:

```sh
docker run --rm --entrypoint sh ghcr.io/alneb/inkwell -c \
  'zgrep -E "^\*(ColorModel|OutputMode|MediaType|PageSize) " /usr/share/ppd/hpcups/hp-deskjet_2050_j510_series.ppd.gz' | cut -d: -f1
```

`check-config` reports names the PPD does not know.
