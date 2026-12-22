# Contributing

Bug reports and pull requests are welcome, and so are reports about printers. For a printer, include
its model and the output of `inkwell status` and `inkwell device-id`; remove the serial number
(`SN:…`). Please report security problems with
[GitHub's private form](https://github.com/Alneb/inkwell/security/advisories/new).

## Building and testing

```sh
(cd web && npm ci && npm run build)       # the web app is built into the program
cargo fmt --all
cargo clippy --workspace --all-targets
cargo test --workspace
```

Tests that need Ghostscript, HPLIP or Tesseract are skipped where they are missing. None needs a
printer.

Everything can be tried with a recorded one:

```sh
cargo run -- --config tests/dev/inkwell.json --fake tests/fixtures/deskjet2050 serve
(cd web && npm run dev)                            # the web app with live reload
(cd web && npm run test:ui && npm run test:notes)  # browser tests, need Chromium
```

Set `ppd` in `tests/dev/inkwell.json` to where your system keeps the file.

`tests/ipp-conformance.sh` runs the IPP Everywhere tests of CUPS against a running inkwell.

## Where things are

| | |
|---|---|
| `web/` | the web app (Svelte 5) |
| `crates/inkwell` | the program: commands, server, web API |
| `crates/inkwell-ipp`, `-escl`, `-sane` | the network protocols |
| `crates/inkwell-device`, `-ledm` | USB, and HP's status and scan protocol |
| `crates/inkwell-pipeline`, `-ppd`, `-raster`, `-pcl` | from a document to printer data |
| `crates/inkwell-scan` | cleaning and cropping scans |
| `crates/inkwell-spool` | the job queue (SQLite) |
| `filters/` | page filters |

By contributing you agree that your work is published under the [AGPL-3.0-or-later](LICENSE).
