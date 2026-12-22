# Install

## 1. The configuration

Get [compose.yaml](../deploy/compose.yaml) and [inkwell.example.json](../deploy/inkwell.example.json),
saved as `inkwell.json` next to it. Change at least:

- `ppd`: the file for your printer, see [PRINTERS.md](PRINTERS.md);
- `PageSize`: `A4` or `Letter`;
- `ipp.name`: how the printer is called on your devices.

Check it with `docker compose run --rm inkwell check-config`.

## 2. Access to the printer

The container runs as user 1000 and needs to open the printer's USB device. Find it with `lsusb`:

```
Bus 001 Device 004: ID 03f0:8711 HP, Inc Deskjet 2050 J510
```

and look at its owner:

```sh
stat -c '%g %G' /dev/bus/usb/001/004
```

Put that group number in `group_add`. If the group is `root`, add a udev rule on the host first. Use
your printer's numbers:

```sh
echo 'SUBSYSTEM=="usb", ATTR{idVendor}=="03f0", ATTR{idProduct}=="8711", MODE="0660", GROUP="lp"' |
  sudo tee /etc/udev/rules.d/60-inkwell.rules
sudo udevadm control --reload && sudo udevadm trigger
```

Only one program can use the printer. Remove it from CUPS and stop `ipp-usb` on this computer if they
run.

## 3. Start

```sh
docker compose up -d
docker compose exec inkwell inkwell --config /config/inkwell.json status
```

`status` shows the printer's state and ink. The web app is at `http://<host>:8631`.

## 4. Let devices find it

Phones and computers find printers through mDNS, which comes from the host's Avahi. Write the file it
needs:

```sh
docker compose run --rm inkwell avahi-service --admin-url http://<host>:8631/ |
  sudo tee /etc/avahi/services/inkwell.service
```

Repeat this after changing the printer's name or options. The ports outside the container must be the
same as inside, because this file contains them.

A firewall must allow TCP 8631, TCP 6566-6574 (only for SANE) and UDP 5353 from the local network.

## Reverse proxy and sign-in

inkwell has no accounts of its own. On the local networks nobody signs in. A proxy that signs people
in can pass their name on:

```json
"web": {
  "trusted_proxies": ["172.18.0.2"],
  "user_header": "Remote-User",
  "admins": ["alice"]
}
```

- The header is believed only from `trusted_proxies`.
- `admins` can pause the printer, cancel anyone's jobs and see the settings.
- Requests from outside `guest_networks` need a name.

The proxy must allow large uploads and must not buffer answers (nginx: `client_max_body_size 100m;`
and `proxy_buffering off;`). Printing from phones uses port 8631 directly.

## Updating

`docker compose pull && docker compose up -d`. Jobs and scans are kept in the volume.

## Without a container

Building needs Rust and Node.js. Running needs Ghostscript, HPLIP's `hpcups` with its PPD files, and
optionally Tesseract.

```sh
(cd web && npm ci && npm run build)
cargo build --release
target/release/inkwell --config inkwell.json serve
```
