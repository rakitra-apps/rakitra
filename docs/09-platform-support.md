# 09 · Dukungan platform

## Arsitektur CPU

x86_64 dan aarch64. Binary dibuild statis (musl) agar jalan di semua distro, termasuk Alpine, tanpa bergantung pada versi glibc.

## Distro

| Tier | Distro | Arti |
|---|---|---|
| 1 | Debian 12/13, Ubuntu 22.04/24.04, Alpine 3.20+ | Diuji penuh di CI setiap PR & rilis |
| 2 | Rocky/Alma/RHEL 9+, Fedora | Diuji di CI setiap rilis, bug diperbaiki dengan prioritas normal |
| 3 | Arch, openSUSE, Gentoo | Best effort / komunitas |

## Abstraksi per distro

Perbedaan antar distro diisolasi lewat tiga trait di `rakitra-helper`:

| Trait | Implementasi |
|---|---|
| `ServiceManager` | systemd, OpenRC |
| `PackageManager` | apt, dnf, apk, pacman, zypper |
| `Firewall` | nftables langsung (sama di semua distro, tabel `inet rakitra`) |

Init system dideteksi sekali saat helper mulai (`/run/systemd/system` atau `/run/openrc`; tanpa keduanya helper menolak mulai). Deteksi distro memakai `/etc/os-release`. Distro yang tidak dikenali ditolak saat setup dengan pesan yang jelas; tidak ada tebakan diam-diam.

## Kebutuhan minimum

- Kernel Linux ≥ 5.15 (Landlock, cgroup v2, `SocketBindAllow`), nftables.
- 1 vCPU, 512 MB RAM, 5 GB disk kosong (di luar kebutuhan aplikasi).
- Akses root saat instalasi.

## Client

| Binary | Platform |
|---|---|
| `rakitra` (CLI/TUI) | Linux, macOS, Windows |
| `rakitra-vpn` | Linux & macOS (Fase 3), Windows (Fase 4) |
