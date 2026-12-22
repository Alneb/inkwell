# inkwell

A print and scan server for HP USB printers, with a web app made for phones.

Plug an old HP inkjet into a small computer, and every phone and computer at home can print and scan
with it, without installing a driver.

- **Print** from Android, iPhone, Windows, macOS and Linux. They find the printer by themselves
  (AirPrint, Mopria, IPP Everywhere). Or upload a PDF in the web app.
- **Scan** from the same devices (eSCL, SANE), or in the web app: watch the page arrive, crop, turn,
  clean up, sort pages, add notes and a signature, and save a searchable PDF.
- **Copy**, including both sides of an ID card on one sheet.
- **Two-sided printing** on printers that cannot do it: it prints the fronts, tells you how to put the
  paper back, and prints the backs.
- **Ink levels and errors** in plain words.
- **Send scans** to Paperless-ngx or a folder.
- English and Spanish.

| | |
|---|---|
| ![Home](docs/img/home.png) | ![Scanning](docs/img/scan.png) |

One program replaces CUPS, a driver setup, a scan server and a web front end for them.

## Does it work with my printer?

It needs an HP printer connected by USB that reports its state over LEDM, as many HP inkjets since
about 2010 do. It is developed on a **Deskjet 2050 J510**, the only model tested so far.
[docs/PRINTERS.md](docs/PRINTERS.md) says how to check yours in a minute. Reports are welcome.

## Quick start

```sh
mkdir inkwell && cd inkwell
curl -fsSLO https://raw.githubusercontent.com/Alneb/inkwell/main/deploy/compose.yaml
curl -fsSL -o inkwell.json https://raw.githubusercontent.com/Alneb/inkwell/main/deploy/inkwell.example.json
# edit inkwell.json: your printer's PPD and paper size
docker compose up -d
```

Open `http://<host>:8631`. [docs/INSTALL.md](docs/INSTALL.md) has the details, and how phones find the
printer.

No printer at hand? This plays back a recorded one:

```sh
docker compose run --rm --service-ports inkwell --fake /usr/share/inkwell/fixtures/deskjet2050 serve
```

## Documentation

| | |
|---|---|
| [Install](docs/INSTALL.md) | container, USB access, finding the printer on the network, reverse proxy |
| [Printers](docs/PRINTERS.md) | checking and setting up your model |
| [Configuration](docs/CONFIGURATION.md) | every option |
| [Connecting devices](docs/DEVICES.md) | phones, Windows, macOS, Linux |
| [Filters](docs/FILTERS.md) | changing pages before they print |
| [Contributing](CONTRIBUTING.md) | building, tests, where things are |

## Safety

Everyone on your local network can print and scan without signing in, as with an ordinary network
printer. Do not open the ports to the internet. For access from outside, use a VPN or a
[proxy with sign-in](docs/INSTALL.md#reverse-proxy-and-sign-in).

## Thanks

inkwell uses [HPLIP](https://developers.hp.com/hp-linux-imaging-and-printing)'s hpcups driver,
[Ghostscript](https://ghostscript.com/) and [Tesseract](https://github.com/tesseract-ocr/tesseract),
and learned from [CUPS](https://openprinting.github.io/cups/),
[PAPPL](https://github.com/michaelrsweet/pappl) and
[AirSane](https://github.com/SimulPiscator/AirSane). inkwell is not affiliated with HP.

## License

[AGPL-3.0-or-later](LICENSE)
