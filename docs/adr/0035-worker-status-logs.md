# 0035 · Status dan log app di worker dibaca lewat kanal

- **Status**: Diterima
- **Tanggal**: 2026-12-23
- **Pengusul**: pengelola proyek
- **Disetujui oleh**: owner, 2026-12-23 (rencana M7, "lanjut ke 7.5d dan 7.5e sampai selesai")

## Konteks

Status instance dibaca dengan `systemctl show` oleh `rakitrad` sendiri, tanpa hak istimewa ([ADR 0010](0010-native-runtime-systemd.md)), sedangkan log dibaca helper (`ReadLogs`). Untuk app di worker, kedua pembacaan itu harus terjadi di worker.

## Keputusan

1. **Status**: permintaan disk baru `status` (`app`, `port`) dan jawaban `status` (`state`, `sub_state`, `main_pid`, `restarts`; versi pesan 7). Agent di worker menjalankan `systemctl show` untuk unit instance itu, dengan batas waktu dan batas keluaran yang sama dengan di main. Nama keadaan dibawa sebagai teks (`InstanceState::name`); teks yang tidak dikenal menjadi `other`.
2. **Log**: tidak ada pesan baru. `ReadLogs` sudah boleh diteruskan agent ke helper-nya (`may_relay`), dan jawabannya sudah dibatasi 48 KiB agar muat satu frame.
3. `Seat::status` dan `Seat::logs` memakai kedua jalur itu untuk app di worker; untuk app di main tidak berubah. Worker yang tidak tersambung memberi galat `Remote` yang terlihat oleh pemanggil.
4. **Metrik tidak termasuk.** Rakitra belum punya metrik per app di main, jadi tidak ada yang dikirim balik; metrik masuk bersama fitur metrik itu sendiri.
