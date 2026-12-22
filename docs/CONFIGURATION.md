# Configuration

One JSON file, `/config/inkwell.json` in the container, or the path given with `--config`. Start from
[the example](../deploy/inkwell.example.json). `inkwell check-config` checks it. Restart to apply a
change.

## Printer

| option | |
|---|---|
| `ppd` | the printer's PPD file ([PRINTERS.md](PRINTERS.md)) |
| `hpcups` | the driver, `/usr/lib/cups/filter/hpcups` in the container |
| `defaults` | PPD choices for jobs that do not say otherwise. `PageSize` is required |
| `spool_dir` | where jobs and scans are kept |
| `usb_id`, `usb_serial` | which printer, when several are connected |
| `scaling` | `auto` (default: real size when it fits), `fit` or `none` |
| `manual_duplex` | present: offer two-sided printing by turning the paper, see below |
| `filters` | programs that change pages before printing ([FILTERS.md](FILTERS.md)) |
| `gs` | Ghostscript, when it is not on `PATH` |

### Turning the paper

`"manual_duplex": {}` suits printers that take paper from behind and put it out in front. Otherwise:

| option | |
|---|---|
| `reverse_backs` | the backs are printed last sheet first |
| `turn_long_edge`, `turn_short_edge` | turn the backs by 180° for binding on that edge |
| `instructions` | what to tell people |
| `translations` | the same in other languages: `{"es": "…"}` |

Try with a three-page document before printing something long.

## Network printer: `ipp`

| option | |
|---|---|
| `name`, `location`, `info` | how it appears on devices |
| `listen` | address and port, also of the web app: `0.0.0.0:8631` |
| `color_modes` | `monochrome` and `color`, each with PPD choices |
| `qualities` | `3` draft, `4` normal and `5` best, each with PPD choices |
| `media_types` | paper kinds, each with PPD choices |
| `pages_per_minute`, `pages_per_minute_color` | the speed told to devices |
| `max_document_bytes` | the largest document, 512 MB by default |

## Network scanner: `sane`

Leave this out if you do not need SANE. Scanning from phones and the web app works without it.

| option | |
|---|---|
| `listen` | `0.0.0.0:6566` by default. SANE clients expect this port |
| `data_ports` | the first and last port for transfers, so a firewall can allow them |
| `allow` | networks that may scan. Default: private networks |

## Web app: `web`

| option | |
|---|---|
| `guest_networks` | where no sign-in is needed. Default: private networks |
| `trusted_proxies`, `user_header`, `admins` | [sign-in through a proxy](INSTALL.md#reverse-proxy-and-sign-in) |

## Searchable scans: `ocr`

| option | |
|---|---|
| `tesseract` | the program, `/usr/bin/tesseract` in the container |
| `languages` | codes joined with `+`, such as `eng+deu`. Default `eng` |
| `args`, `env` | extra arguments and environment |

The image has English and Spanish. For others, build it with
`--build-arg OCR_LANGUAGES="eng deu fra"`.

## Sending scans: `send`

```json
"send": {
  "paperless": { "url": "http://paperless:8000", "token_file": "/run/secrets/paperless", "tags": ["scan"] },
  "folders": [
    { "name": "Files", "url": "https://files.example.com/scans/{user}/", "token_file": "/run/secrets/files" },
    { "name": "Archive", "dir": "/archive" }
  ]
}
```

**Paperless-ngx**, one of two ways:

- `url` and `token_file`: through its API. You can choose tags, and the app shows when the document has
  been filed. `public_url` is the address for people, if it differs.
- `inbox`: its consume folder, mounted into the container.

**Folders**: `dir` is a folder in the container. `url` is an address that accepts uploads with `PUT`,
such as WebDAV or [fileparty](https://github.com/Alneb/fileparty). The secret in `token_file` is sent
as a bearer token, or with `"auth": "basic"` as `user:password`. `{user}` becomes the person's name.

`"guests": false` on any of them limits it to people who are signed in.
