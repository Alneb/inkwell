# Connecting devices

These need the [Avahi file](INSTALL.md#4-let-devices-find-it), and the device on the same network.

**Android.** The printer appears in the print dialog. If it does not, turn on *Default Print Service* or
install *Mopria Print Service*. *Mopria Scan* scans.

**iPhone and iPad.** The printer appears under *Print* in the share menu. Scan with the web app.

**macOS.** *System Settings → Printers & Scanners → Add Printer*. It also appears there as a scanner.

**Windows.** *Settings → Bluetooth & devices → Printers & scanners → Add device*. If it is not found,
choose *Add manually* and enter `http://<host>:8631/ipp/print`.

**Linux.** Desktops with CUPS find it by themselves. By hand:

```sh
lpadmin -p inkwell -E -v ipp://<host>:8631/ipp/print -m everywhere
```

Scanning programs find it with `sane-airscan` installed. To use SANE's own protocol, add the server to
`/etc/sane.d/net.conf`.

**The web app** at `http://<host>:8631` works everywhere and can be added to a phone's home screen.

## It does not appear

- Does `http://<host>:8631` open? If not, check the server and the firewall.
- Does `avahi-browse -rt _ipp._tcp` show it on another computer? If not, check the Avahi file, and that
  the Wi-Fi does not separate its devices ("client isolation", guest networks).
