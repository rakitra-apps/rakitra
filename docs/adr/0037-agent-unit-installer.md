# 0037 · Unit agent dan `install.sh join`

- **Status**: Diterima
- **Tanggal**: 2026-12-23
- **Pengusul**: pengelola proyek
- **Disetujui oleh**: owner, 2026-12-23 (rencana M7, "lanjut ke 7.5d dan 7.5e sampai selesai")

## Konteks

Peran agent ([ADR 0028](0028-agent-role.md)) dan klien join ([ADR 0036](0036-worker-join-client.md)) sudah ada, tetapi worker belum bisa dipasang: tidak ada unit systemd untuk agent, direktori statusnya belum dibuat, dan installer hanya memasang server main.

## Keputusan

1. **`rakitra-agent.service`** menjalankan `rakitrad --role agent --agent-state-dir /var/lib/rakitra-agent --proxy-uid <uid proxy>` sebagai user `rakitrad` yang sama (tidak ada user baru). Pengerasannya sama dengan `rakitrad.service`, dengan `ReadWritePaths` hanya `/var/lib/rakitra-agent` dan `/srv/rakitra`, dan tanpa kredensial master key (agent tidak punya database). `Requires=rakitra-helper.service`, `Wants=rakitra-proxy.service`. `ConditionPathExists=/var/lib/rakitra-agent/main` menahan start sebelum join selesai (`join` menulis `main` terakhir).
2. **tmpfiles**: `/var/lib/rakitra-agent` 0700 `rakitrad:rakitrad`.
3. **`install-files.sh --role main|worker`** (bawaan `main`). Peran `worker` tidak membuat direktori maupun master key, mengaktifkan helper, proxy, dan agent (bukan `rakitrad`), dan menolak host yang sudah menjalankan `rakitrad.service`: satu host satu peran.
4. **`install.sh join <https://panel> --name <nama>`** menjalankan lima langkah installer yang sama (termasuk verifikasi cosign) dengan peran `worker`, lalu meminta token tanpa gema dari `/dev/tty` (atau `RAKITRA_JOIN_TOKEN` untuk skrip), menjalankan `rakitra join --no-input` sebagai `rakitrad` dengan token lewat stdin, dan memulai ulang `rakitra-agent`. Token tidak pernah menjadi argumen. Bila join gagal, berkas tetap terpasang dan perintah yang sama bisa diulang dengan token baru. `--no-start` hanya memasang berkas: tidak join, tidak memulai.
5. Unit agent selalu terpasang, juga di main, tetapi tidak diaktifkan di sana.

## Konsekuensi

- Pembaruan sertifikat belum ada: setelah satu tahun worker harus di-join ulang (ADR 0026) sampai 7.5e-3.
- Belum diuji di VM sungguhan (10.2); pemeriksaan `packaging/check.sh` dan `installer/check.sh` hanya memeriksa tata letak dan sintaks unit.
