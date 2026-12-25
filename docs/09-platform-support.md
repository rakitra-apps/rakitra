# 09 · Dukungan platform

## Arsitektur CPU

x86_64 dan aarch64. Binary dibuild statis (musl) agar jalan di semua distro, termasuk Alpine, tanpa bergantung pada versi glibc.

## Distro

| Tier | Distro | Arti |
|---|---|---|
| 1 | Debian 12/13, Ubuntu 22.04/24.04, Alpine 3.25 ([installer](adr/0041-alpine-installer.md)) | Diuji penuh di CI setiap PR & rilis |
| 2 | Rocky/Alma/RHEL 9+, Fedora | Diuji di CI setiap rilis, bug diperbaiki dengan prioritas normal |
| 3 | Arch, openSUSE, Gentoo | Best effort / komunitas |

## Abstraksi per distro

Perbedaan antar distro diisolasi lewat tiga trait di `rakitra-helper`:

| Trait | Implementasi |
|---|---|
| `ServiceManager` | systemd, OpenRC |
| `PackageManager` | apt, dnf, apk, pacman, zypper |
| `Firewall` | nftables langsung (sama di semua distro, tabel `inet rakitra`) |

### Fitur yang tidak setara di OpenRC

Isolasi (`rakitra-run`: user, capability, cgroup, mount, Landlock, seccomp) sama di kedua init dan diuji dengan skenario `isolation` yang sama ([ADR 0040](adr/0040-openrc-service-manager.md)). `rakitra-run` hanya menjalankan app di OpenRC; di image systemd yang kernelnya belum punya Landlock ABI 4 (Debian 12, Ubuntu 22.04), skenario itu memastikan `rakitra-run` menolak dulu, lalu memeriksa sisa sandbox dengan `--allow-degraded`. Yang berbeda ada di pengawasan proses dan log, dan harus ditampilkan apa adanya oleh CLI, API, dan Web UI (Fase 2), bukan disembunyikan:

| Fitur | systemd | OpenRC (`supervise-daemon`) |
|---|---|---|
| Restart bila proses keluar dengan kode 0 | tidak (`Restart=on-failure`) | ya |
| Hitungan restart (`restarts`) | `NRestarts` | tidak ada: selalu 0 |
| Prioritas log | dari journal | tidak ada: `priority` kosong |
| Waktu entri log | per baris | waktu tulis terakhir berkas log |
| Penyimpanan log | journal | `/var/log/rakitra/<app>.log`, 2 × 8 MiB per app |
| `ProtectClock`, `ProtectHostname` mandiri | ya | tidak |
| `/dev/shm` di dalam sandbox app | ada | tidak ada |
| Build dan menjalankan app Node | ya | belum: binary Node yang dipin dibangun untuk glibc ([ADR 0012](adr/0012-builds-and-toolchains.md)). Go, binary, dan situs statis berjalan |

Kolom `restarts` dan `priority` di API adalah `null` atau 0 di OpenRC; klien yang menampilkannya wajib menulis "tidak tersedia di OpenRC", bukan angka 0 yang menyesatkan.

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
