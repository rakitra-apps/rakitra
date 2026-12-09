# Rakitra

Platform self-hosted untuk deploy dan mengelola aplikasi, database, domain, dan SSL di server sendiri. Ringan (target 1 vCPU / 512 MB RAM), aman secara default, dan **tidak mewajibkan Docker**.

> **Status**: tahap konsep. Belum ada kode yang bisa dipakai. Lihat [roadmap](docs/10-roadmap.md).

## Kenapa Rakitra

- **Docker opsional**: app bisa jalan native (systemd/OpenRC), di Podman/Docker, atau campuran.
- **Ringan**: SQLite embedded dan proxy sendiri; komponen Rakitra ditargetkan ≤ ~45 MB RAM saat idle.
- **Aman sejak instalasi**: hanya port 80/443 terbuka, control plane tidak berjalan sebagai root, panel bisa dibuat private (hanya via SSH tunnel/VPN), MFA dan passkey.
- **Satu API, tiga antarmuka**: CLI, TUI, dan Web UI.
- **Multi-server**: worker terhubung ke server utama lewat mTLS di port 443.

## Dokumentasi

- [Dokumentasi desain](docs/README.md)
- [Aturan kolaborasi](CONTRIBUTING.md)
- [Changelog](CHANGELOG.md)

## Lisensi

[AGPL-3.0](LICENSE)
