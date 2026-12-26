# 0043. Pembersihan app yang dihapus mengikuti server tempat ia berjalan

- Status: Diterima
- Tanggal: 2026-12-25

## Konteks

Menghapus app menghapus barisnya dan menulis baris `app_cleanups` untuk dikerjakan mesin deploy ([ADR 0011](0011-deployments-and-releases.md)). Baris itu hanya menyimpan nama. Sesudah baris app hilang, server tempatnya berjalan tidak bisa diketahui, sehingga pembersihan dijalankan di server utama. Untuk app di worker, unit, proses, data, env file, dan user `rk-<app>` tertinggal, sementara nama dan port-nya dianggap bebas.

## Keputusan

- Migrasi 0024 menambah `app_cleanups.server_id`. `delete_app` mengisinya dalam transaksi yang sama.
- Mesin deploy membersihkan di server itu. Selama worker tidak tersambung, barisnya tetap ada, sehingga nama dan port belum dipakai ulang.
- Baris lama (`server_id` NULL) diperlakukan seperti sebelumnya.
- `server remove` membuang pembersihan yang masih menunggu untuk worker itu. Penghapusan worker juga cara mencabut aksesnya, jadi tidak boleh tertahan oleh worker yang sudah hilang.

## Akibat

- Menghapus app di worker yang sedang mati selesai begitu worker kembali.
- Kalau worker dihapus sebelum pembersihan selesai, sisa di mesin itu menjadi tanggungan operator: bersihkan atau instal ulang mesin tersebut sebelum di-join lagi.
