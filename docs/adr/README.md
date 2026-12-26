# Architecture Decision Records (ADR)

ADR mencatat keputusan teknis yang penting: apa yang diputuskan, kenapa, dan apa konsekuensinya. Tujuannya agar keputusan tidak dipertanyakan ulang tanpa alasan baru, dan agar Claude Code maupun kontributor lain tahu batasannya.

## Kapan wajib membuat ADR

- Menambah atau mengganti dependensi besar (runtime, framework, crypto, database driver)
- Mengubah batas privilege (apa yang dijalankan sebagai root, siapa boleh bicara ke siapa)
- Mengubah format protokol IPC, API publik, skema `rakitra.toml`, atau format penyimpanan
- Pengecualian aturan (mis. memakai `unsafe`, menurunkan threshold test untuk suatu crate)
- Menyimpang dari dokumen di `docs/`
- Keputusan yang owner minta untuk dicatat

## Cara membuat

1. Salin [0000-template.md](0000-template.md) menjadi `NNNN-judul-singkat.md` (nomor urut berikutnya).
2. Isi dengan status `Diusulkan`, lalu ajukan lewat PR.
3. Owner memutuskan: `Diterima`, `Ditolak`, atau minta revisi.
4. ADR yang sudah diterima tidak diubah isinya. Kalau keputusan berubah, buat ADR baru dengan status `Menggantikan NNNN`, lalu ubah status ADR lama menjadi `Digantikan oleh NNNN`.

## Daftar

Keputusan konsep awal (lisensi, multi-server, DNS-01, distro, domain, mode panel, proses kerja) tercatat di [00-overview](../00-overview.md#keputusan). ADR baru dimulai dari `0001`.

| No | Judul | Status |
|---|---|---|
| [0001](0001-monorepo.md) | Satu repository (monorepo), tanpa submodule | Diterima |
| [0002](0002-ipc-wire-format.md) | Format wire IPC: JSON dengan length prefix | Diterima |
| [0003](0003-rusqlite.md) | Akses SQLite lewat `rusqlite`, bukan `sqlx` | Diterima |
| [0004](0004-local-api.md) | API lokal `rakitrad` lewat Unix socket | Diterima; akses socket digantikan oleh [0009](0009-api-authentication.md) |
| [0005](0005-fuzzing-harness.md) | Kerangka fuzzing: lisensi libFuzzer dan entry point `rakitrad` | Diterima |
| [0006](0006-system-test-vm.md) | Lingkungan test sistem: VM QEMU dari cloud image resmi | Diterima |
| [0007](0007-audit-retention.md) | Retensi `audit_log` dan backup pra-migrasi | Diterima |
| [0008](0008-secret-encryption.md) | Enkripsi secret: format, master key, dan rotasi | Diterima |
| [0009](0009-api-authentication.md) | Autentikasi dan otorisasi API `rakitrad` | Diterima |
| [0010](0010-native-runtime-systemd.md) | Runtime native di systemd: operasi helper, unit, dan tata letak file | Diterima |
| [0011](0011-deployments-and-releases.md) | Deployment, rilis, dan instance: data, state machine, dan pemulihan | Diterima |
| [0012](0012-builds-and-toolchains.md) | Build dan toolchain: di mana build berjalan, dari mana toolchain datang | Diterima |
| [0013](0013-rakitra-toml.md) | Skema `rakitra.toml` dan tipe binary | Diterima |
| [0014](0014-webhooks.md) | Webhook GitHub dan GitLab | Diterima |
| [0015](0015-env-file-and-app-logs.md) | Env file saat deploy dan log app | Diterima |
| [0016](0016-cli.md) | CLI `rakitra`: transport, sesi, dan output | Diterima |
| [0017](0017-proxy-config.md) | `rakitra-proxy`: route table, `proxy.sock`, dan penerusan HTTP/1.1 | Diterima |
| [0018](0018-proxy-tls.md) | `rakitra-proxy`: TLS, sertifikat, HTTP/2, redirect, dan security headers | Diterima |
| [0019](0019-acme.md) | ACME: klien di `rakitrad`, tantangan lewat proxy, dan jadwal perpanjangan | Diterima |
| [0020](0020-static-sites.md) | Static site: dilayani proxy dari salinan read-only | Diterima |
| [0021](0021-zero-downtime-deploy.md) | Zero-downtime deploy: health check, perpindahan upstream, dan drain | Diterima |
| [0022](0022-panel-mode.md) | Mode panel: public dan private | Diterima |
| [0023](0023-panel-domain-row.md) | Domain panel sebagai baris `domains` tanpa app | Diterima |
| [0024](0024-host-hardening.md) | Hardening host lewat helper: firewall dengan konfirmasi | Diterima |
| [0025](0025-setup-wizard.md) | Wizard `rakitra setup`: lewat rakitrad, bukan langsung ke helper | Diterima |
| [0026](0026-internal-ca-and-join.md) | CA internal, token join, dan pencabutan worker | Diterima |
| [0027](0027-agent-channel.md) | Kanal agent: ALPN di 443, mTLS berakhir di rakitrad | Diterima |
| [0028](0028-agent-role.md) | Peran agent dan desired state berupa file berversi | Diterima |
| [0029](0029-worker-secrets.md) | Secret untuk worker: disegel ke kunci publik worker | Diterima |
| [0030](0030-remote-execution.md) | Deploy ke worker: build di worker, perintah dari main | Diterima |
| [0031](0031-worker-disk-work.md) | Pekerjaan disk di worker lewat kanal | Diterima |
| [0032](0032-deploy-target.md) | Mesin deploy memilih target: worker membuat rencana build | Diterima |
| [0033](0033-upload-to-worker.md) | Unggahan sumber dialirkan per potongan ke worker | Diterima |
| [0034](0034-worker-proxy.md) | Satu proxy per server: route dan sertifikat dikirim lewat kanal | Diterima |
| [0035](0035-worker-status-logs.md) | Status dan log app di worker dibaca lewat kanal | Diterima |
| [0036](0036-worker-join-client.md) | Klien join di worker: `rakitra join` | Diterima |
| [0037](0037-agent-unit-installer.md) | Unit agent dan `install.sh join` | Diterima |
| [0038](0038-worker-certificate-renewal.md) | Pembaruan sertifikat worker lewat kanal | Diterima |
| [0039](0039-rakitra-run.md) | `rakitra-run`: launcher sandbox untuk OpenRC | Diterima |
| [0040](0040-openrc-service-manager.md) | `ServiceManager` OpenRC: unit, status, log, dan build di Alpine | Diterima |
| [0041](0041-alpine-installer.md) | Installer Alpine: skrip OpenRC, master key berupa file, pengerasan host tanpa systemd | Diterima |
| [0042](0042-dns-01.md) | DNS-01: trait `DnsProvider`, cek propagasi ke nameserver otoritatif, dan kredensial provider | Diterima |
| [0043](0043-app-cleanup-server.md) | Pembersihan app yang dihapus mengikuti server tempat ia berjalan | Diterima |
